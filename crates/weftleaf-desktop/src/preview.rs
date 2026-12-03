//! Weftleaf Desktop preview adapter built on the standalone [`weftleaf_markdown`] component kit.
//!
//! Strictly read-only, zero WebView, remote images are NEVER auto-loaded, raw HTML is rendered as
//! literal text (never executed), and local images are fetched via daemon IPC with a 16 MiB cache cap.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::{
    AnyElement, Context, Image, ImageFormat, ImageSource, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};
use weftleaf_core::{
    BufferRevision, LinkKind, LocalImageAsset, LocalImageFormat, SourceId, VaultId,
};
use weftleaf_markdown::{Block, ImageRenderRequest, MarkdownDocument, MarkdownTheme, MarkdownView};

use crate::theme::radius;
use crate::view_models::ViewMode;
use crate::views::WeftleafApp;

/// Maximum cached parsed documents (spec section 19.5: bounded derived preview cache).
const MAX_PREVIEW_CACHE_ENTRIES: usize = 12;
/// Maximum in-memory local image cache budget (spec section 19.5: 16 MiB cap).
const MAX_IMAGE_CACHE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub struct PreviewCache {
    order: VecDeque<(SourceId, BufferRevision)>,
    entries: HashMap<(SourceId, BufferRevision), Arc<MarkdownDocument>>,
}

impl PreviewCache {
    pub fn get_or_parse(
        &mut self,
        source_id: SourceId,
        buffer_rev: BufferRevision,
        text: &str,
    ) -> Arc<MarkdownDocument> {
        let key = (source_id, buffer_rev);
        if let Some(existing) = self.entries.get(&key) {
            return Arc::clone(existing);
        }

        let parsed = Arc::new(MarkdownDocument::parse(text));
        self.entries.insert(key, Arc::clone(&parsed));
        self.order.push_back(key);
        while self.order.len() > MAX_PREVIEW_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        parsed
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }
}

#[derive(Clone)]
pub enum CachedImageState {
    Loading,
    Loaded {
        image: Arc<Image>,
        relative_path: String,
        byte_len: usize,
    },
    Failed(String),
}

#[derive(Default)]
pub struct LocalImageCache {
    total_bytes: usize,
    order: VecDeque<(VaultId, String)>,
    entries: HashMap<(VaultId, String), CachedImageState>,
}

impl LocalImageCache {
    pub fn get(&self, vault_id: VaultId, key: &str) -> Option<&CachedImageState> {
        self.entries.get(&(vault_id, key.to_string()))
    }

    pub fn mark_loading(&mut self, vault_id: VaultId, key: String) {
        self.entries
            .insert((vault_id, key), CachedImageState::Loading);
    }

    pub fn insert_asset(&mut self, vault_id: VaultId, key: String, asset: LocalImageAsset) {
        let fmt = match asset.format {
            LocalImageFormat::Png => ImageFormat::Png,
            LocalImageFormat::Jpeg => ImageFormat::Jpeg,
            LocalImageFormat::Gif => ImageFormat::Gif,
            LocalImageFormat::Webp => ImageFormat::Webp,
            LocalImageFormat::Bmp => ImageFormat::Bmp,
            LocalImageFormat::Svg => ImageFormat::Svg,
            LocalImageFormat::Ico => ImageFormat::Ico,
            LocalImageFormat::Tiff => ImageFormat::Tiff,
        };
        let byte_len = asset.bytes.len();
        let gpui_img = Arc::new(Image::from_bytes(fmt, asset.bytes));
        let cache_key = (vault_id, key);

        if let Some(CachedImageState::Loaded { byte_len: old, .. }) =
            self.entries.remove(&cache_key)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old);
        }

        self.entries.insert(
            cache_key.clone(),
            CachedImageState::Loaded {
                image: gpui_img,
                relative_path: asset.relative_path,
                byte_len,
            },
        );
        self.order.push_back(cache_key);
        self.total_bytes = self.total_bytes.saturating_add(byte_len);

        while self.total_bytes > MAX_IMAGE_CACHE_BYTES {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(CachedImageState::Loaded {
                byte_len: ev_len, ..
            }) = self.entries.remove(&evict_key)
            {
                self.total_bytes = self.total_bytes.saturating_sub(ev_len);
            }
        }
    }

    pub fn mark_failed(&mut self, vault_id: VaultId, key: String, reason: String) {
        self.entries
            .insert((vault_id, key), CachedImageState::Failed(reason));
    }

    pub fn clear(&mut self) {
        self.total_bytes = 0;
        self.order.clear();
        self.entries.clear();
    }
}

impl WeftleafApp {
    pub(crate) fn current_parsed_markdown(
        &mut self,
        cx: &gpui_kit::App,
    ) -> Option<Arc<MarkdownDocument>> {
        let session = self.session.as_ref()?;
        let source_id = session.source_id;
        let buf_rev = session.buffer_revision;
        let text = self.editor.current_text(cx);
        Some(self.preview_cache.get_or_parse(source_id, buf_rev, &text))
    }

    pub(crate) fn active_doc_has_mermaid(&mut self, cx: &gpui_kit::App) -> bool {
        self.current_parsed_markdown(cx)
            .is_some_and(|doc| doc.has_mermaid())
    }

    pub(crate) fn trigger_local_image_load(
        &mut self,
        vault_id: VaultId,
        from_relative_path: String,
        raw_target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cache_key = format!("{from_relative_path}::{raw_target}");
        if self.image_cache.get(vault_id, &cache_key).is_some() {
            return;
        }
        self.image_cache.mark_loading(vault_id, cache_key.clone());
        let client = self.service_client.clone();
        let target_for_req = raw_target.clone();
        let from_for_req = from_relative_path.clone();

        cx.spawn_in(window, async move |this, cx| {
            let res = client
                .read_local_image(vault_id, from_for_req, target_for_req)
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(asset) => view.image_cache.insert_asset(vault_id, cache_key, asset),
                    Err(err) => {
                        view.image_cache
                            .mark_failed(vault_id, cache_key, err.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_preview_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let Some(parsed) = self.current_parsed_markdown(cx) else {
            return div()
                .id("preview-empty")
                .flex_1()
                .p(px(24.0))
                .text_size(px(13.5))
                .text_color(p.text_secondary)
                .child("暂无可预览的笔记")
                .into_any_element();
        };

        let Some(session) = self.session.as_ref() else {
            return div().id("preview-none").into_any_element();
        };
        let vault_id = session.vault_id;
        let from_rel = session.relative_path.clone();
        let (scope_hi, scope_lo) = session.source_id.as_uuid().as_u64_pair();
        let mermaid_scope = scope_hi ^ scope_lo;

        // Collect local image targets and kick off bounded lazy IPC loads via daemon.
        let local_targets = parsed.collect_local_image_targets();
        for target in &local_targets {
            if weftleaf_core::is_image_path(target) {
                self.trigger_local_image_load(
                    vault_id,
                    from_rel.clone(),
                    target.clone(),
                    window,
                    cx,
                );
            }
        }

        // Snapshot cached states for any referenced local attachments so the image_renderer
        // closure stays lightweight and owned.
        let mut image_states: HashMap<String, CachedImageState> = HashMap::new();
        for target in &local_targets {
            let cache_key = format!("{from_rel}::{target}");
            if let Some(state) = self.image_cache.get(vault_id, &cache_key) {
                image_states.insert(target.clone(), state.clone());
            }
        }

        let mut md_theme = MarkdownTheme::for_dark(p.is_dark)
            .with_bg(p.panel_bg)
            .with_base_font_size(self.user_config.preview_font_size)
            .with_max_reading_width(self.user_config.preview_max_width)
            .with_code_line_numbers(self.user_config.preview_code_line_numbers);
        md_theme.line_height_ratio = self.user_config.preview_line_height;
        md_theme.link = p.accent;
        md_theme.link_hover = p.accent;
        md_theme.link_underline = p.accent.opacity(0.45);
        md_theme.wikilink_hover_bg = p.accent_soft;
        md_theme.blockquote_bar = p.accent.opacity(0.65);
        let note_title = compute_display_title(&from_rel, &parsed);
        let compact = self.view_mode == ViewMode::Split;

        let weak_link = cx.entity().downgrade();
        let weak_wiki = cx.entity().downgrade();
        let weak_tag = cx.entity().downgrade();
        let weak_block = cx.entity().downgrade();
        let weak_copy = cx.entity().downgrade();
        let weak_img = cx.entity().downgrade();

        let mut view = MarkdownView::new("weftleaf-preview-scroll", &parsed, &md_theme)
            .compact_padding(compact)
            .mermaid_scope(mermaid_scope)
            .mermaid_default_mode(self.mermaid_preview_mode)
            .mermaid_mode_generation(self.mermaid_mode_generation)
            .on_link(move |url, is_external, window, cx| {
                if is_external {
                    cx.open_url(&url);
                } else {
                    let _ = weak_link.update(cx, |this, cx| {
                        this.activate_link(LinkKind::MarkdownLink, url.clone(), window, cx);
                    });
                }
            })
            .on_wikilink(move |target, window, cx| {
                let _ = weak_wiki.update(cx, |this, cx| {
                    this.activate_link(LinkKind::WikiLink, target.clone(), window, cx);
                });
            })
            .on_tag(move |tag, window, cx| {
                let _ = weak_tag.update(cx, |this, cx| {
                    this.open_search_with_tag(tag.clone(), window, cx);
                });
            })
            .on_block_click(move |line, window, cx| {
                let _ = weak_block.update(cx, |this, cx| {
                    this.jump_editor_to_line(line, window, cx);
                });
            })
            .on_copy_code(move |_code, _window, cx| {
                let _ = weak_copy.update(cx, |this, cx| {
                    this.info_notice = Some("已复制代码块内容到剪贴板".to_string());
                    cx.notify();
                });
            })
            .image_renderer(move |req, theme| {
                render_desktop_attachment(req, &image_states, theme, weak_img.clone())
            });

        if let Some(title) = note_title {
            view = view.document_title(title);
        }

        view.into_element()
    }
}

/// Computes the top-level Obsidian-style inline note title when helpful (always shown when
/// frontmatter properties exist or when the body doesn't already begin with the exact same H1).
fn compute_display_title(relative_path: &str, doc: &MarkdownDocument) -> Option<String> {
    let file_stem = relative_path
        .rsplit('/')
        .next()
        .unwrap_or(relative_path)
        .strip_suffix(".md")
        .or_else(|| {
            relative_path
                .rsplit('/')
                .next()
                .unwrap_or(relative_path)
                .strip_suffix(".markdown")
        })
        .unwrap_or(relative_path)
        .trim();

    let candidate = doc
        .frontmatter
        .as_ref()
        .and_then(|fm| fm.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(file_stem);

    if candidate.is_empty() {
        return None;
    }

    let has_properties = doc
        .frontmatter
        .as_ref()
        .is_some_and(|fm| !fm.properties.is_empty());
    if has_properties {
        return Some(candidate.to_string());
    }

    let first_h1_matches = matches!(
        doc.blocks.first(),
        Some(Block::Heading {
            level: 1,
            plain_text,
            ..
        }) if plain_text.trim().eq_ignore_ascii_case(candidate)
    );
    if first_h1_matches {
        None
    } else {
        Some(candidate.to_string())
    }
}

fn render_desktop_attachment(
    req: ImageRenderRequest,
    image_states: &HashMap<String, CachedImageState>,
    theme: &MarkdownTheme,
    weak_app: gpui_kit::WeakEntity<WeftleafApp>,
) -> AnyElement {
    if req.is_remote {
        let remote_url = req.target.clone();
        return div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .px(px(14.0))
            .py(px(10.0))
            .my(px(4.0))
            .rounded(radius::LG)
            .bg(theme.surface_subtle)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .text_color(theme.text_secondary)
                    .child(format!(
                        "远程图片未自动加载（默认隐私保护）：{}",
                        if req.alt.is_empty() {
                            req.target.as_str()
                        } else {
                            req.alt.as_str()
                        }
                    )),
            )
            .child(
                Button::new(("open-remote-img", req.id_index))
                    .outline()
                    .compact()
                    .label("在浏览器打开")
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&remote_url);
                    }),
            )
            .into_any_element();
    }

    match image_states.get(&req.target) {
        Some(CachedImageState::Loaded {
            image,
            relative_path,
            ..
        }) => {
            let rel_for_click = relative_path.clone();
            let img_id = image.id();
            let hover_border = theme.link;
            let caption = if req.alt.is_empty() {
                req.target.as_str()
            } else {
                req.alt.as_str()
            };
            div()
                .id(("prev-local-img-card", req.id_index))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .my(px(6.0))
                .p(px(10.0))
                .rounded(radius::LG)
                .bg(theme.surface_subtle)
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .hover(move |s| s.border_color(hover_border))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = weak_app.update(cx, |view, cx| {
                        view.request_open_path(rel_for_click.clone(), None, true, window, cx);
                    });
                })
                .child(
                    img(ImageSource::Image(Arc::clone(image)))
                        .id(("prev-local-img", img_id))
                        .max_w(px(640.0))
                        .max_h(px(400.0))
                        .rounded(radius::SM),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(format!("{caption} ({relative_path}) · 点击查看大图")),
                )
                .into_any_element()
        }
        Some(CachedImageState::Loading) => div()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(radius::LG)
            .bg(theme.surface_subtle)
            .border_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .text_color(theme.text_secondary)
            .child(format!("正在加载本地附件：{}…", req.target))
            .into_any_element(),
        Some(CachedImageState::Failed(reason)) => div()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(radius::LG)
            .bg(theme.surface_subtle)
            .border_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .text_color(theme.text_secondary)
            .child(format!("本地附件 `{}` 暂不可预览（{reason}）", req.target))
            .into_any_element(),
        None => div()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(radius::LG)
            .bg(theme.surface_subtle)
            .border_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .text_color(theme.text_secondary)
            .child(if req.is_wiki_embed {
                format!("![[{}]]", req.target)
            } else {
                format!("本地附件：{}", req.target)
            })
            .into_any_element(),
    }
}
