//! Native GPUI read-only Markdown preview renderer and bounded caches (spec sections 10.1, 10.3, 19.5).
//!
//! Strictly read-only, zero WebView, remote images are NEVER auto-loaded, raw HTML is rendered as
//! literal text (never executed), and local images are fetched via daemon IPC with a 16 MiB cache cap.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::{
    AnyElement, Context, FontWeight, Image, ImageFormat, ImageSource, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    img, px, relative,
};
use weftleaf_core::markdown::{
    ParsedMarkdown, PreviewBlock, PreviewInline, PreviewListItem, parse_markdown,
};
use weftleaf_core::{
    BufferRevision, LinkKind, LocalImageAsset, LocalImageFormat, SourceId, VaultId,
};

use crate::theme::WeftleafPalette;
use crate::views::WeftleafApp;

/// Maximum cached parsed documents (spec section 19.5: bounded derived preview cache).
const MAX_PREVIEW_CACHE_ENTRIES: usize = 12;
/// Maximum in-memory local image cache budget (spec section 19.5: 16 MiB cap).
const MAX_IMAGE_CACHE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub struct PreviewCache {
    order: VecDeque<(SourceId, BufferRevision)>,
    entries: HashMap<(SourceId, BufferRevision), Arc<ParsedMarkdown>>,
}

impl PreviewCache {
    pub fn get_or_parse(
        &mut self,
        source_id: SourceId,
        buffer_rev: BufferRevision,
        text: &str,
    ) -> Arc<ParsedMarkdown> {
        let key = (source_id, buffer_rev);
        if let Some(existing) = self.entries.get(&key) {
            return Arc::clone(existing);
        }

        let parsed = Arc::new(parse_markdown(text));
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
    ) -> Option<Arc<ParsedMarkdown>> {
        let session = self.session.as_ref()?;
        let source_id = session.source_id;
        let buf_rev = session.buffer_revision;
        let text = self.editor.current_text(cx);
        Some(self.preview_cache.get_or_parse(source_id, buf_rev, &text))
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
    ) -> impl IntoElement + use<> {
        let p = self.palette;
        let Some(parsed) = self.current_parsed_markdown(cx) else {
            return div()
                .id("preview-empty")
                .flex_1()
                .p(px(16.0))
                .text_size(px(13.0))
                .text_color(p.text_secondary)
                .child("暂无可预览的笔记");
        };

        let Some(session) = self.session.as_ref() else {
            return div().id("preview-none");
        };
        let vault_id = session.vault_id;
        let from_rel = session.relative_path.clone();

        // Collect local image targets referenced in the current preview and kick off lazy loads.
        let mut local_targets = Vec::new();
        collect_local_image_targets(&parsed.preview.blocks, &mut local_targets);
        for target in local_targets {
            self.trigger_local_image_load(vault_id, from_rel.clone(), target, window, cx);
        }

        let mut body = div()
            .id("weftleaf-preview-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(10.0))
            .bg(p.panel_bg)
            .text_color(p.text_primary)
            .text_size(px(15.0))
            .line_height(relative(1.65));

        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .pb(px(6.0))
                .border_b_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child("原生只读预览（点击区块可定位源码行，绝不反向改写原文）"),
                ),
        );

        if let Some(fm) = &parsed.preview.frontmatter {
            let mut fm_card = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child(if fm.unknown_key_count > 0 {
                            format!(
                                "YAML Frontmatter（只读展示 · 保留 {} 个扩展字段原文）",
                                fm.unknown_key_count
                            )
                        } else {
                            "YAML Frontmatter（只读展示）".to_string()
                        }),
                );

            for (k, v) in &fm.entries {
                fm_card = fm_card.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child(format!("{k}:")),
                        )
                        .child(div().text_color(p.text_primary).child(v.clone())),
                );
            }
            body = body.child(fm_card);
        }

        let mut id_counter = 0usize;
        for block in &parsed.preview.blocks {
            body = body.child(self.render_preview_block(
                block,
                vault_id,
                &from_rel,
                &mut id_counter,
                p,
                cx,
            ));
        }

        body
    }

    fn render_preview_block(
        &self,
        block: &PreviewBlock,
        vault_id: VaultId,
        from_rel: &str,
        id_counter: &mut usize,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        *id_counter += 1;
        let block_id = *id_counter;

        match block {
            PreviewBlock::Heading {
                level,
                inlines,
                range,
                ..
            } => {
                let (font_px, top_pad) = match level {
                    1 => (24.0, 8.0),
                    2 => (20.0, 6.0),
                    3 => (17.0, 4.0),
                    4 => (15.5, 4.0),
                    _ => (14.5, 2.0),
                };
                let target_line = range.start_line;
                let mut row = div()
                    .id(("prev-h", block_id))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_baseline()
                    .gap(px(4.0))
                    .pt(px(top_pad))
                    .pb(px(3.0))
                    .text_size(px(font_px))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .hover(move |s| s.bg(p.hover_bg))
                    .rounded(px(4.0))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.jump_editor_to_line(target_line, window, cx);
                    }));
                for inline in inlines {
                    row = row.child(
                        self.render_preview_inline(inline, vault_id, from_rel, id_counter, p, cx),
                    );
                }
                row.into_any_element()
            }
            PreviewBlock::Paragraph { inlines, range } => {
                let target_line = range.start_line;
                let mut para = div()
                    .id(("prev-p", block_id))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_baseline()
                    .gap_y(px(2.0))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if target_line > 0 {
                            view.jump_editor_to_line(target_line, window, cx);
                        }
                    }));
                for inline in inlines {
                    para = para.child(
                        self.render_preview_inline(inline, vault_id, from_rel, id_counter, p, cx),
                    );
                }
                para.into_any_element()
            }
            PreviewBlock::CodeBlock {
                language,
                code,
                unsupported_notice,
                range,
            } => {
                let target_line = range.start_line;
                let lang_label = language.as_deref().unwrap_or("plain");
                let mut card = div()
                    .id(("prev-code", block_id))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(p.sidebar_bg)
                    .border_1()
                    .border_color(p.border)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.jump_editor_to_line(target_line, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!("代码块 · {lang_label}"))
                            .child(format!("L{}-L{}", range.start_line, range.end_line)),
                    );
                if let Some(notice) = unsupported_notice {
                    card = card.child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .bg(p.status_warn_bg)
                            .text_size(px(11.0))
                            .text_color(p.status_warn)
                            .child(notice.clone()),
                    );
                }
                card = card.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(relative(1.45))
                        .text_color(p.text_primary)
                        .child(code.trim_end_matches('\n').to_string()),
                );
                card.into_any_element()
            }
            PreviewBlock::BlockQuote { blocks, .. } => {
                let mut bq = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .pl(px(12.0))
                    .py(px(4.0))
                    .border_l_2()
                    .border_color(p.accent)
                    .text_color(p.text_secondary);
                for child in blocks {
                    bq = bq.child(
                        self.render_preview_block(child, vault_id, from_rel, id_counter, p, cx),
                    );
                }
                bq.into_any_element()
            }
            PreviewBlock::List {
                ordered_start,
                items,
                ..
            } => {
                let mut list_el = div().flex().flex_col().gap(px(4.0)).pl(px(8.0));
                for (idx, item) in items.iter().enumerate() {
                    list_el = list_el.child(self.render_list_item(
                        item,
                        ordered_start.map(|s| s + idx as u64),
                        vault_id,
                        from_rel,
                        id_counter,
                        p,
                        cx,
                    ));
                }
                list_el.into_any_element()
            }
            PreviewBlock::Table { headers, rows, .. } => {
                let mut table = div()
                    .flex()
                    .flex_col()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border)
                    .overflow_hidden();

                if !headers.is_empty() {
                    let mut hrow = div()
                        .flex()
                        .flex_row()
                        .bg(p.sidebar_bg)
                        .border_b_1()
                        .border_color(p.border);
                    for cell in headers {
                        let mut cdiv = div()
                            .flex_1()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD);
                        for inline in cell {
                            cdiv = cdiv.child(self.render_preview_inline(
                                inline, vault_id, from_rel, id_counter, p, cx,
                            ));
                        }
                        hrow = hrow.child(cdiv);
                    }
                    table = table.child(hrow);
                }

                for row in rows {
                    let mut rdiv = div().flex().flex_row().border_b_1().border_color(p.border);
                    for cell in row {
                        let mut cdiv = div()
                            .flex_1()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .px(px(8.0))
                            .py(px(5.0))
                            .text_size(px(13.0));
                        for inline in cell {
                            cdiv = cdiv.child(self.render_preview_inline(
                                inline, vault_id, from_rel, id_counter, p, cx,
                            ));
                        }
                        rdiv = rdiv.child(cdiv);
                    }
                    table = table.child(rdiv);
                }

                table.into_any_element()
            }
            PreviewBlock::ThematicBreak { .. } => div()
                .h(px(1.0))
                .w_full()
                .my(px(6.0))
                .bg(p.border)
                .into_any_element(),
            PreviewBlock::RawHtml { raw, .. } => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child("原始 HTML（仅原文展示，不执行脚本）"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_primary)
                        .child(raw.clone()),
                )
                .into_any_element(),
            PreviewBlock::UnsupportedBlock { label, raw, .. } => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(p.status_warn_bg)
                .border_1()
                .border_color(p.status_warn)
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.status_warn)
                        .child(label.clone()),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_primary)
                        .child(raw.clone()),
                )
                .into_any_element(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_list_item(
        &self,
        item: &PreviewListItem,
        ordered_num: Option<u64>,
        vault_id: VaultId,
        from_rel: &str,
        id_counter: &mut usize,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bullet = match item.task_checked {
            Some(true) => "[✓]".to_string(),
            Some(false) => "[ ]".to_string(),
            None => match ordered_num {
                Some(n) => format!("{n}."),
                None => "•".to_string(),
            },
        };
        let bullet_color = if item.task_checked == Some(true) {
            p.status_ok
        } else {
            p.text_secondary
        };

        let mut content = div().flex().flex_col().flex_1().min_w_0().gap(px(4.0));
        for child in &item.blocks {
            content = content
                .child(self.render_preview_block(child, vault_id, from_rel, id_counter, p, cx));
        }

        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(bullet_color)
                    .child(bullet),
            )
            .child(content)
            .into_any_element()
    }

    fn render_preview_inline(
        &self,
        inline: &PreviewInline,
        vault_id: VaultId,
        from_rel: &str,
        id_counter: &mut usize,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        *id_counter += 1;
        let inline_id = *id_counter;

        match inline {
            PreviewInline::Text(text) => div().child(text.clone()).into_any_element(),
            PreviewInline::Strong(children) => {
                let mut el = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .font_weight(FontWeight::BOLD);
                for c in children {
                    el = el.child(
                        self.render_preview_inline(c, vault_id, from_rel, id_counter, p, cx),
                    );
                }
                el.into_any_element()
            }
            PreviewInline::Emphasis(children) => {
                let mut el = div().flex().flex_row().flex_wrap().italic();
                for c in children {
                    el = el.child(
                        self.render_preview_inline(c, vault_id, from_rel, id_counter, p, cx),
                    );
                }
                el.into_any_element()
            }
            PreviewInline::Strikethrough(children) => {
                let mut el = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .line_through()
                    .text_color(p.text_secondary);
                for c in children {
                    el = el.child(
                        self.render_preview_inline(c, vault_id, from_rel, id_counter, p, cx),
                    );
                }
                el.into_any_element()
            }
            PreviewInline::InlineCode(code) => div()
                .px(px(5.0))
                .py(px(1.0))
                .mx(px(2.0))
                .rounded(px(4.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .text_size(px(13.0))
                .text_color(p.text_primary)
                .child(code.clone())
                .into_any_element(),
            PreviewInline::Link {
                url,
                inlines,
                is_external,
                ..
            } => {
                let target_url = url.clone();
                let external = *is_external;
                let mut link_el = div()
                    .id(("prev-lnk", inline_id))
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(2.0))
                    .text_color(p.accent)
                    .underline()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if external {
                            cx.open_url(&target_url);
                        } else {
                            view.activate_link(
                                LinkKind::MarkdownLink,
                                target_url.clone(),
                                window,
                                cx,
                            );
                        }
                    }));
                if inlines.is_empty() {
                    link_el = link_el.child(url.clone());
                } else {
                    for c in inlines {
                        link_el = link_el.child(
                            self.render_preview_inline(c, vault_id, from_rel, id_counter, p, cx),
                        );
                    }
                }
                if external {
                    link_el = link_el.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child("↗"),
                    );
                }
                link_el.into_any_element()
            }
            PreviewInline::WikiLink {
                raw_target,
                display,
                ..
            } => {
                let target = raw_target.clone();
                div()
                    .id(("prev-wiki", inline_id))
                    .px(px(6.0))
                    .py(px(1.0))
                    .mx(px(2.0))
                    .rounded(px(4.0))
                    .bg(p.accent_soft)
                    .text_color(p.accent)
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .hover(move |s| s.bg(p.selected_bg))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.activate_link(LinkKind::WikiLink, target.clone(), window, cx);
                    }))
                    .child(format!("[[{display}]]"))
                    .into_any_element()
            }
            PreviewInline::Tag(tag) => {
                let tag_clone = tag.clone();
                div()
                    .id(("prev-tag", inline_id))
                    .px(px(6.0))
                    .py(px(1.0))
                    .mx(px(2.0))
                    .rounded(px(999.0))
                    .bg(p.sidebar_bg)
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(12.0))
                    .text_color(p.accent)
                    .hover(move |s| s.bg(p.hover_bg))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_search_with_tag(tag_clone.clone(), window, cx);
                    }))
                    .child(format!("#{tag}"))
                    .into_any_element()
            }
            PreviewInline::Image {
                url,
                alt,
                is_remote,
                ..
            } => {
                if *is_remote {
                    let remote_url = url.clone();
                    return div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .p(px(8.0))
                        .my(px(4.0))
                        .rounded(px(6.0))
                        .bg(p.sidebar_bg)
                        .border_1()
                        .border_color(p.border)
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_secondary)
                                .child(format!(
                                    "远程图片未自动加载（默认隐私保护）：{}",
                                    if alt.is_empty() { url } else { alt }
                                )),
                        )
                        .child(
                            Button::new(("open-remote-img", inline_id))
                                .outline()
                                .compact()
                                .label("在浏览器打开")
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&remote_url);
                                }),
                        )
                        .into_any_element();
                }

                self.render_local_attachment_box(vault_id, from_rel, url, alt, inline_id, p)
            }
            PreviewInline::WikiEmbed {
                target_path, alt, ..
            } => {
                let caption = alt.as_deref().unwrap_or(target_path.as_str());
                self.render_local_attachment_box(
                    vault_id,
                    from_rel,
                    target_path,
                    caption,
                    inline_id,
                    p,
                )
            }
            PreviewInline::SoftBreak => div().child(" ").into_any_element(),
            PreviewInline::HardBreak => div().w_full().h(px(4.0)).into_any_element(),
            PreviewInline::RawHtml(html) => div()
                .px(px(4.0))
                .rounded(px(4.0))
                .bg(p.sidebar_bg)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(html.clone())
                .into_any_element(),
            PreviewInline::UnsupportedInline { raw, .. } => div()
                .px(px(4.0))
                .rounded(px(4.0))
                .bg(p.status_warn_bg)
                .text_size(px(12.0))
                .text_color(p.status_warn)
                .child(raw.clone())
                .into_any_element(),
        }
    }

    fn render_local_attachment_box(
        &self,
        vault_id: VaultId,
        from_rel: &str,
        raw_target: &str,
        caption: &str,
        _inline_id: usize,
        p: WeftleafPalette,
    ) -> AnyElement {
        let cache_key = format!("{from_rel}::{raw_target}");
        match self.image_cache.get(vault_id, &cache_key) {
            Some(CachedImageState::Loaded {
                image,
                relative_path,
                ..
            }) => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .my(px(4.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .child(
                    img(ImageSource::Image(Arc::clone(image)))
                        .max_w(px(560.0))
                        .max_h(px(360.0))
                        .rounded(px(4.0)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(format!("{caption} ({relative_path})")),
                )
                .into_any_element(),
            Some(CachedImageState::Loading) => div()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(format!("正在加载本地附件：{raw_target}…"))
                .into_any_element(),
            Some(CachedImageState::Failed(reason)) => div()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(format!("本地附件 `{raw_target}` 暂不可预览（{reason}）"))
                .into_any_element(),
            None => div()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(format!("![[{raw_target}]]"))
                .into_any_element(),
        }
    }
}

fn collect_local_image_targets(blocks: &[PreviewBlock], out: &mut Vec<String>) {
    for block in blocks {
        match block {
            PreviewBlock::Heading { inlines, .. } | PreviewBlock::Paragraph { inlines, .. } => {
                collect_inline_image_targets(inlines, out);
            }
            PreviewBlock::BlockQuote { blocks, .. } => collect_local_image_targets(blocks, out),
            PreviewBlock::List { items, .. } => {
                for item in items {
                    collect_local_image_targets(&item.blocks, out);
                }
            }
            PreviewBlock::Table { headers, rows, .. } => {
                for cell in headers {
                    collect_inline_image_targets(cell, out);
                }
                for row in rows {
                    for cell in row {
                        collect_inline_image_targets(cell, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_inline_image_targets(inlines: &[PreviewInline], out: &mut Vec<String>) {
    for inline in inlines {
        match inline {
            PreviewInline::Image {
                url,
                is_remote: false,
                ..
            } => {
                if !out.contains(url) {
                    out.push(url.clone());
                }
            }
            PreviewInline::WikiEmbed { target_path, .. } => {
                if is_previewable_image_ext(target_path) && !out.contains(target_path) {
                    out.push(target_path.clone());
                }
            }
            PreviewInline::Strong(c)
            | PreviewInline::Emphasis(c)
            | PreviewInline::Strikethrough(c)
            | PreviewInline::Link { inlines: c, .. } => collect_inline_image_targets(c, out),
            _ => {}
        }
    }
}

fn is_previewable_image_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
        || lower.ends_with(".bmp")
        || lower.ends_with(".svg")
}
