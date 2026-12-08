//! Weftleaf Desktop preview adapter built on the standalone [`weftleaf_markdown`] component kit.
//!
//! Read-only native preview. Supported HTML maps to text styles; other tags display as source.
//! Local images are fetched via daemon IPC; remote images are only fetched when the user opted in
//! (settings switch) or explicitly loaded one image from its context menu. Both share one bounded
//! 16 MiB decoded-bytes cache.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Div, Hsla, Image, ImageFormat, ImageSource,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ObjectFit,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    WeakEntity, Window, div, img, px, relative,
};
use weftleaf_core::{
    BufferRevision, ImageDimensions, LinkKind, LocalImageFormat, SourceId, VaultId, VaultKind,
    inspect_image_dimensions, is_image_path, validate_image_dimensions,
};
use weftleaf_markdown::{
    ImageRenderRequest, MarkdownDocument, MarkdownSelectionController, MarkdownTheme, MarkdownView,
    MdIcon,
};

use crate::icons::{WeftleafIcon, compact_icon_button, sized_icon};
use crate::inline_edit::{InlineTitleSurface, note_file_stem};
use crate::remote_image::{FetchError, display_file_name, display_host, validate_remote_url};
use crate::split_panes::PaneId;
use crate::theme::{radius, resolve_mono_font, resolve_text_font};
use crate::view_models::{ImageLightboxState, ViewMode};
use crate::views::WeftleafApp;

/// Maximum cached parsed documents (spec section 19.5: bounded derived preview cache).
const MAX_PREVIEW_CACHE_ENTRIES: usize = 12;
/// Maximum in-memory decoded image budget shared by local and remote images (spec 19.5: 16 MiB).
const MAX_IMAGE_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Bounded number of "released" markers kept so evicted images are not reloaded in a loop.
const MAX_EVICTED_MARKERS: usize = 256;
/// Tallest an inline preview image is drawn before it is scaled down (keeps aspect ratio).
const MAX_INLINE_IMAGE_HEIGHT: f32 = 560.0;
/// Width cap for placeholder / status cards so they read as compact inline objects.
const STATUS_CARD_MAX_WIDTH: f32 = 520.0;
/// Shared hover group for the inline image frame.
const IMAGE_FRAME_GROUP: &str = "weftleaf-preview-image";
/// Maximum interval between two clicks on the same image to count as a double-click fallback.
const IMAGE_DOUBLE_CLICK_MAX_MS: u128 = 500;
/// Maximum pointer travel between two clicks on the same image to count as a double-click fallback.
const IMAGE_DOUBLE_CLICK_MAX_DIST: f32 = 8.0;

/// Detects a double-click on an image using both GPUI's native `click_count` and a bounded
/// timestamp + distance fallback for Windows reliability.
pub(crate) fn is_image_double_click(
    click_count: usize,
    image_id: u64,
    pos: (f32, f32),
    now: Instant,
    last_click: Option<(Instant, (f32, f32), u64)>,
) -> bool {
    if click_count >= 2 {
        return true;
    }
    last_click.is_some_and(|(prev_t, (px, py), prev_id)| {
        prev_id == image_id
            && now.duration_since(prev_t).as_millis() <= IMAGE_DOUBLE_CLICK_MAX_MS
            && (pos.0 - px).hypot(pos.1 - py) <= IMAGE_DOUBLE_CLICK_MAX_DIST
    })
}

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

/// Identity of a cached preview image.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImageKey {
    /// A vault attachment resolved by the daemon relative to the referencing note.
    Local {
        vault_id: VaultId,
        from: String,
        target: String,
    },
    /// An opt-in `http(s)` image URL.
    Remote(String),
}

impl ImageKey {
    pub fn local(vault_id: VaultId, from: &str, target: &str) -> Self {
        Self::Local {
            vault_id,
            from: from.to_string(),
            target: target.to_string(),
        }
    }
}

#[derive(Clone)]
pub struct LoadedImage {
    pub image: Arc<Image>,
    /// Vault-relative path for local attachments (used to open the full-size file preview).
    pub relative_path: Option<String>,
    pub byte_len: usize,
    pub dimensions: Option<ImageDimensions>,
}

#[derive(Clone)]
pub enum CachedImageState {
    /// In flight; the token rejects stale completions after a retry or cache clear.
    Loading(u64),
    Loaded(LoadedImage),
    Failed(String),
    /// Released to honour the byte budget. Never reloaded automatically (prevents load/evict
    /// churn when one document references more than the budget); the user can reload it.
    Evicted,
}

/// Bounded LRU cache for decoded preview images (local and remote share one byte budget).
#[derive(Default)]
pub struct ImageCache {
    total_bytes: usize,
    next_token: u64,
    /// Loaded entries only, least recently used first.
    order: VecDeque<ImageKey>,
    evicted: VecDeque<ImageKey>,
    entries: HashMap<ImageKey, CachedImageState>,
}

impl ImageCache {
    pub fn get(&self, key: &ImageKey) -> Option<&CachedImageState> {
        self.entries.get(key)
    }

    /// Snapshots all currently loaded preview images as lightweight `Arc<Image>` handles.
    pub fn snapshot_loaded_images(&self) -> HashMap<ImageKey, Arc<Image>> {
        self.entries
            .iter()
            .filter_map(|(k, v)| match v {
                CachedImageState::Loaded(loaded) => Some((k.clone(), Arc::clone(&loaded.image))),
                _ => None,
            })
            .collect()
    }

    /// Marks `key` as loading and returns the token the completion must present.
    pub fn begin_load(&mut self, key: ImageKey) -> u64 {
        self.remove_entry(&key);
        self.next_token = self.next_token.wrapping_add(1);
        let token = self.next_token;
        self.entries.insert(key, CachedImageState::Loading(token));
        token
    }

    fn is_current(&self, key: &ImageKey, token: u64) -> bool {
        matches!(self.entries.get(key), Some(CachedImageState::Loading(t)) if *t == token)
    }

    pub fn finish_loaded(
        &mut self,
        key: &ImageKey,
        token: u64,
        format: LocalImageFormat,
        bytes: Vec<u8>,
        relative_path: Option<String>,
        dimensions: Option<ImageDimensions>,
    ) {
        if !self.is_current(key, token) {
            return;
        }
        let byte_len = bytes.len();
        let image = Arc::new(Image::from_bytes(gpui_format(format), bytes));
        self.entries.insert(
            key.clone(),
            CachedImageState::Loaded(LoadedImage {
                image,
                relative_path,
                byte_len,
                dimensions,
            }),
        );
        self.order.push_back(key.clone());
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.evict_over_budget(key);
    }

    pub fn finish_failed(&mut self, key: &ImageKey, token: u64, reason: String) {
        if self.is_current(key, token) {
            self.entries
                .insert(key.clone(), CachedImageState::Failed(reason));
        }
    }

    /// Pre-populates the cache with freshly saved image bytes so preview renders immediately.
    pub fn insert_loaded(
        &mut self,
        key: ImageKey,
        format: LocalImageFormat,
        bytes: Vec<u8>,
        relative_path: Option<String>,
        dimensions: Option<ImageDimensions>,
    ) {
        self.remove_entry(&key);
        let token = self.begin_load(key.clone());
        self.finish_loaded(&key, token, format, bytes, relative_path, dimensions);
    }

    /// Drops an in-flight marker without recording a failure (e.g. fetch queue busy).
    pub fn cancel(&mut self, key: &ImageKey, token: u64) {
        if self.is_current(key, token) {
            self.entries.remove(key);
        }
    }

    /// Forgets any state for `key` so the next request loads it again.
    pub fn forget(&mut self, key: &ImageKey) {
        self.remove_entry(key);
    }

    /// Marks a loaded entry as most recently used (visible images survive eviction longest).
    pub fn touch(&mut self, key: &ImageKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key)
            && pos + 1 != self.order.len()
            && let Some(k) = self.order.remove(pos)
        {
            self.order.push_back(k);
        }
    }

    pub fn clear(&mut self) {
        self.total_bytes = 0;
        self.order.clear();
        self.evicted.clear();
        self.entries.clear();
    }

    fn remove_entry(&mut self, key: &ImageKey) {
        if let Some(CachedImageState::Loaded(loaded)) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(loaded.byte_len);
            self.order.retain(|k| k != key);
        }
    }

    fn evict_over_budget(&mut self, newest: &ImageKey) {
        while self.total_bytes > MAX_IMAGE_CACHE_BYTES && self.order.len() > 1 {
            let Some(victim) = self.order.pop_front() else {
                break;
            };
            if &victim == newest {
                self.order.push_back(victim);
                continue;
            }
            if let Some(CachedImageState::Loaded(loaded)) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(loaded.byte_len);
            }
            self.entries
                .insert(victim.clone(), CachedImageState::Evicted);
            self.evicted.push_back(victim);
        }
        while self.evicted.len() > MAX_EVICTED_MARKERS {
            if let Some(old) = self.evicted.pop_front()
                && matches!(self.entries.get(&old), Some(CachedImageState::Evicted))
            {
                self.entries.remove(&old);
            }
        }
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

fn gpui_format(format: LocalImageFormat) -> ImageFormat {
    match format {
        LocalImageFormat::Png => ImageFormat::Png,
        LocalImageFormat::Jpeg => ImageFormat::Jpeg,
        LocalImageFormat::Gif => ImageFormat::Gif,
        LocalImageFormat::Webp => ImageFormat::Webp,
        LocalImageFormat::Bmp => ImageFormat::Bmp,
        LocalImageFormat::Svg => ImageFormat::Svg,
        LocalImageFormat::Ico => ImageFormat::Ico,
        LocalImageFormat::Tiff => ImageFormat::Tiff,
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
        cx: &mut Context<Self>,
    ) {
        let key = ImageKey::local(vault_id, &from_relative_path, &raw_target);
        if self.image_cache.get(&key).is_some() {
            return;
        }
        let token = self.image_cache.begin_load(key.clone());
        let client = self.service_client.clone();

        cx.spawn(async move |this, cx| {
            let res = client
                .read_local_image(vault_id, from_relative_path, raw_target)
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(asset) => {
                        let dims = inspect_image_dimensions(asset.format, &asset.bytes);
                        match validate_image_dimensions(dims) {
                            Ok(()) => view.image_cache.finish_loaded(
                                &key,
                                token,
                                asset.format,
                                asset.bytes,
                                Some(asset.relative_path),
                                dims,
                            ),
                            Err(reason) => view.image_cache.finish_failed(&key, token, reason),
                        }
                    }
                    Err(err) => view.image_cache.finish_failed(&key, token, err.message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a remote fetch unless one is loaded or in flight. `Err` means the bounded queue is
    /// busy; nothing was recorded, so a later render (or the user) can simply try again.
    pub(crate) fn trigger_remote_image_load(
        &mut self,
        url: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let key = ImageKey::Remote(url.clone());
        if matches!(
            self.image_cache.get(&key),
            Some(CachedImageState::Loading(_) | CachedImageState::Loaded(_))
        ) {
            return Ok(());
        }
        let token = self.image_cache.begin_load(key.clone());
        match self.remote_images.fetch(&url) {
            Err(FetchError::Busy) => {
                self.image_cache.cancel(&key, token);
                Err(FetchError::Busy.message())
            }
            Err(err) => {
                self.image_cache.finish_failed(&key, token, err.message());
                Ok(())
            }
            Ok(rx) => {
                cx.spawn(async move |this, cx| {
                    let res = rx.await.unwrap_or_else(|_| {
                        Err(FetchError::Failed("远程图片加载任务已取消".to_string()))
                    });
                    let _ = this.update(cx, |view, cx| {
                        match res {
                            Ok(image) => view.image_cache.finish_loaded(
                                &key,
                                token,
                                image.format,
                                image.bytes,
                                None,
                                image.dimensions,
                            ),
                            Err(err) => {
                                view.image_cache.finish_failed(&key, token, err.message());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                Ok(())
            }
        }
    }

    /// Explicit user action ("加载此图片" / "重试"): loads one remote image regardless of the
    /// global auto-load preference.
    pub(crate) fn load_remote_image_once(&mut self, url: String, cx: &mut Context<Self>) {
        let key = ImageKey::Remote(url.clone());
        if matches!(
            self.image_cache.get(&key),
            Some(CachedImageState::Failed(_) | CachedImageState::Evicted)
        ) {
            self.image_cache.forget(&key);
        }
        if let Err(message) = self.trigger_remote_image_load(url, cx) {
            tracing::warn!(%message, "remote image load request skipped");
        }
        cx.notify();
    }

    pub(crate) fn reload_local_image(
        &mut self,
        vault_id: VaultId,
        from_relative_path: String,
        raw_target: String,
        cx: &mut Context<Self>,
    ) {
        self.image_cache
            .forget(&ImageKey::local(vault_id, &from_relative_path, &raw_target));
        self.trigger_local_image_load(vault_id, from_relative_path, raw_target, cx);
        cx.notify();
    }

    pub(crate) fn set_remote_image_autoload(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_config.preview_load_remote_images = enabled;
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn render_preview_pane_for(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let Some(parsed) = self.current_parsed_markdown(cx) else {
            return div()
                .id(("preview-empty", pane_id.0))
                .flex_1()
                .p(px(24.0))
                .text_size(px(13.5))
                .text_color(p.text_secondary)
                .child("暂无可预览的笔记")
                .into_any_element();
        };

        let Some(session) = self.session.clone() else {
            return div().id(("preview-none", pane_id.0)).into_any_element();
        };
        let mermaid_mode = self.mermaid_preview_mode;
        let mermaid_gen = self.mermaid_mode_generation;
        let view_mode = self.view_mode;
        let scroll = self.preview_scroll.clone();
        let selection = self.preview_selection.clone();
        self.render_markdown_preview_with(
            pane_id,
            true,
            view_mode,
            &session,
            parsed,
            mermaid_mode,
            mermaid_gen,
            scroll,
            selection,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_markdown_preview_with(
        &mut self,
        pane_id: PaneId,
        is_active_pane: bool,
        view_mode: ViewMode,
        session: &crate::view_models::EditorSession,
        parsed: Arc<MarkdownDocument>,
        mermaid_mode: weftleaf_markdown::MermaidDisplayMode,
        mermaid_mode_generation: u64,
        preview_scroll: weftleaf_markdown::MarkdownScrollController,
        preview_selection: MarkdownSelectionController,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let source_id = session.source_id;
        let is_reading_mode = view_mode.is_reading();
        let readonly = session.is_readonly() || is_reading_mode;
        let vault_id = session.vault_id;
        let from_rel = session.relative_path.clone();
        let (scope_hi, scope_lo) = session.source_id.as_uuid().as_u64_pair();
        let mermaid_scope = (scope_hi ^ scope_lo) ^ pane_id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15);

        // Local attachments: bounded lazy IPC loads via the daemon.
        let local_targets = parsed.collect_local_image_targets();
        for target in &local_targets {
            if is_image_path(target) {
                self.trigger_local_image_load(vault_id, from_rel.clone(), target.clone(), cx);
            }
        }

        // Remote images: only when the user opted in globally. Failed / released entries stay
        // put until the user retries, so this never loops on the network.
        let auto_remote = self.user_config.preview_load_remote_images;
        let remote_targets = parsed.collect_remote_image_targets();
        if auto_remote {
            for url in &remote_targets {
                if validate_remote_url(url).is_ok()
                    && self
                        .image_cache
                        .get(&ImageKey::Remote(url.clone()))
                        .is_none()
                {
                    // A busy queue is retried on a later render triggered by completions.
                    let _ = self.trigger_remote_image_load(url.clone(), cx);
                }
            }
        }

        // Snapshot states (and refresh LRU order) so the renderer closure stays owned and cheap.
        let mut local_states: HashMap<String, CachedImageState> = HashMap::new();
        for target in &local_targets {
            let key = ImageKey::local(vault_id, &from_rel, target);
            self.image_cache.touch(&key);
            if let Some(state) = self.image_cache.get(&key) {
                local_states.insert(target.clone(), state.clone());
            }
        }
        let mut remote_states: HashMap<String, CachedImageState> = HashMap::new();
        for url in &remote_targets {
            let key = ImageKey::Remote(url.clone());
            self.image_cache.touch(&key);
            if let Some(state) = self.image_cache.get(&key) {
                remote_states.insert(url.clone(), state.clone());
            }
        }

        let zoom = self.user_config.ui_zoom;
        let body_font = resolve_text_font(&self.user_config, cx);
        let mono_font = resolve_mono_font(&self.user_config, cx);
        let mut md_theme = MarkdownTheme::for_dark(p.is_dark)
            .with_bg(p.panel_bg)
            .with_body_font_family(body_font)
            .with_mono_font_family(mono_font)
            .with_base_font_size(self.user_config.preview_font_size * zoom)
            .with_max_reading_width(self.user_config.preview_max_width * zoom)
            .with_code_line_numbers(self.user_config.preview_code_line_numbers);
        md_theme.line_height_ratio = self.user_config.preview_line_height;
        md_theme.link = p.accent;
        md_theme.link_hover = p.accent;
        md_theme.link_underline = p.accent.opacity(0.45);
        md_theme.wikilink_hover_bg = p.accent_soft;
        md_theme.blockquote_bar = p.accent.opacity(0.65);
        let note_title = compute_display_title(&from_rel);

        let weak_link = cx.entity().downgrade();
        let weak_wiki = cx.entity().downgrade();
        let weak_tag = cx.entity().downgrade();
        let weak_task = cx.entity().downgrade();
        let weak_block = cx.entity().downgrade();
        let weak_bg = cx.entity().downgrade();
        let weak_copy = cx.entity().downgrade();
        let weak_title = cx.entity().downgrade();
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == VaultKind::Memory);
        let attachments = AttachmentContext {
            local: local_states,
            remote: remote_states,
            auto_remote,
            vault_id,
            from_rel: from_rel.clone(),
            app: cx.entity().downgrade(),
        };

        let active_inline_editor = if is_active_pane && !is_reading_mode {
            self.render_inline_block_editor(source_id, &md_theme, readonly, cx)
        } else {
            None
        };
        let active_title_editor = if is_active_pane && !is_reading_mode {
            self.render_inline_title_editor(
                source_id,
                InlineTitleSurface::Preview,
                md_theme.body_font_family.clone(),
                md_theme.base_font_size * 1.72,
                md_theme.text_heading,
                10.0,
            )
        } else {
            None
        };

        let mut view =
            MarkdownView::new(("weftleaf-preview-scroll", pane_id.0), &parsed, &md_theme)
                .scroll_controller(preview_scroll)
                .mermaid_scope(mermaid_scope)
                .mermaid_default_mode(mermaid_mode)
                .mermaid_mode_generation(mermaid_mode_generation)
                .on_link(move |url, is_external, window, cx| {
                    if is_external {
                        cx.open_url(&url);
                    } else {
                        let _ = weak_link.update(cx, |this, cx| {
                            this.activate_pane(pane_id, window, cx);
                            this.activate_link(LinkKind::MarkdownLink, url.clone(), window, cx);
                        });
                    }
                })
                .on_wikilink(move |target, window, cx| {
                    let _ = weak_wiki.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        this.activate_link(LinkKind::WikiLink, target.clone(), window, cx);
                    });
                })
                .on_tag(move |tag, window, cx| {
                    let _ = weak_tag.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        this.open_search_with_tag(tag.clone(), window, cx);
                    });
                })
                .on_copy_code(move |_code, _window, _cx| {
                    let _ = &weak_copy;
                })
                .image_renderer(move |req, theme| {
                    render_desktop_attachment(req, &attachments, theme)
                });

        if is_reading_mode {
            let weak_sel_focus = cx.entity().downgrade();
            view = view
                .selection_controller(preview_selection.clone())
                .on_selection_focus(move |window, cx| {
                    let _ = weak_sel_focus.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        window.focus(&this.focus_handle, cx);
                    });
                });
        } else {
            view = view
                .on_task_toggle(move |marker_span, next_checked, window, cx| {
                    let _ = weak_task.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        this.toggle_task_checkbox(marker_span, next_checked, window, cx);
                    });
                })
                .on_background_mouse_down(move |window, cx| {
                    let _ = weak_bg.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        this.close_inline_block_edit(window, cx);
                        this.commit_inline_title_edit(false, window, cx);
                    });
                })
                .on_block_activate(move |activation, window, cx| {
                    let _ = weak_block.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        this.activate_inline_block_edit(activation, window, cx);
                    });
                });
        }

        if !readonly {
            let weak_add_prop = cx.entity().downgrade();
            view = view.on_add_property(move |window, cx| {
                let _ = weak_add_prop.update(cx, |this, cx| {
                    this.activate_pane(pane_id, window, cx);
                    this.open_add_property_dialog(window, cx);
                });
            });
        }

        if let Some((span, is_table_cell, editor_el)) = active_inline_editor {
            view = if is_table_cell {
                view.active_edit_table_cell(span, editor_el)
            } else {
                view.active_edit_span(span, editor_el)
            };
        }

        if let Some(title_el) = active_title_editor {
            view = view.document_title_element(title_el);
        } else if let Some(title) = note_title {
            view = view.document_title(title);
            if !is_memory_vault && !is_reading_mode {
                view = view.on_title_activate(move |window, cx| {
                    let _ = weak_title.update(cx, |this, cx| {
                        this.activate_pane(pane_id, window, cx);
                        this.activate_inline_title_edit(InlineTitleSurface::Preview, window, cx);
                    });
                });
            }
        }

        let rendered = view.into_element();
        if is_reading_mode {
            let sel_for_menu = preview_selection;
            let weak_menu = cx.entity().downgrade();
            div()
                .id(("weftleaf-reading-ctx", pane_id.0))
                .size_full()
                .child(rendered)
                .context_menu(move |popup: PopupMenu, _window, _cx| {
                    let selected = sel_for_menu.selected_text();
                    let all_text = sel_for_menu.all_plain_text();
                    let sel_all = sel_for_menu.clone();
                    let weak_all = weak_menu.clone();
                    let has_sel = selected.is_some();
                    popup
                        .min_w(px(160.0))
                        .item(
                            PopupMenuItem::new("复制")
                                .icon(sized_icon(WeftleafIcon::Copy, 14.0))
                                .disabled(!has_sel)
                                .on_click(move |_, _, cx| {
                                    if let Some(text) = selected.clone() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    }
                                }),
                        )
                        .item(
                            PopupMenuItem::new("全选")
                                .disabled(all_text.is_none())
                                .on_click(move |_, window, cx| {
                                    sel_all.select_all();
                                    let _ = weak_all.update(cx, |this, cx| {
                                        this.activate_pane(pane_id, window, cx);
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    });
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("复制全文")
                                .icon(sized_icon(WeftleafIcon::Copy, 14.0))
                                .disabled(all_text.is_none())
                                .on_click(move |_, _, cx| {
                                    if let Some(text) = all_text.clone() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    }
                                }),
                        )
                })
                .into_any_element()
        } else {
            rendered
        }
    }
}

/// Computes the top-level Obsidian-style non-source note title from the file stem.
///
/// The note title is always independent of body Markdown content (including any leading `#`
/// heading on line 1) so title and body never conflict or hide each other.
pub(crate) fn compute_display_title(relative_path: &str) -> Option<String> {
    let file_stem = note_file_stem(relative_path);
    if file_stem.is_empty() {
        return None;
    }
    Some(file_stem.to_string())
}

/// Owned per-render snapshot handed to the Markdown image renderer.
struct AttachmentContext {
    local: HashMap<String, CachedImageState>,
    remote: HashMap<String, CachedImageState>,
    auto_remote: bool,
    vault_id: VaultId,
    from_rel: String,
    app: WeakEntity<WeftleafApp>,
}

type UiAction = Rc<dyn Fn(&mut Window, &mut App)>;
type ImageMouseDownAction = Rc<dyn Fn(&MouseDownEvent, &mut Window, &mut App)>;

fn render_desktop_attachment(
    req: ImageRenderRequest,
    ctx: &AttachmentContext,
    theme: &MarkdownTheme,
) -> AnyElement {
    if req.is_remote {
        render_remote_image(&req, ctx, theme)
    } else {
        render_local_image(&req, ctx, theme)
    }
}

/// Caption shown under a loaded image: the alt text, unless it merely repeats the target.
fn image_caption(req: &ImageRenderRequest) -> Option<String> {
    let alt = req.alt.trim();
    if alt.is_empty() || alt == req.target.trim() {
        return None;
    }
    let file_name = req.target.rsplit(['/', '\\']).next().unwrap_or_default();
    (alt != file_name).then(|| alt.to_string())
}

/// Title shown at the top of the image lightbox modal: prefers explicit alt text, falling back to
/// the target's file name.
fn lightbox_image_title(alt: &str, target: &str, is_remote: bool) -> String {
    let trimmed_alt = alt.trim();
    if !trimmed_alt.is_empty() {
        return trimmed_alt.to_string();
    }
    if is_remote {
        return display_file_name(target).unwrap_or(target).to_string();
    }
    target
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(target)
        .to_string()
}

fn make_image_lightbox_handlers(
    app: &WeakEntity<WeftleafApp>,
    loaded: &LoadedImage,
    title: String,
) -> (ImageMouseDownAction, UiAction) {
    let lightbox = ImageLightboxState {
        image: Arc::clone(&loaded.image),
        title,
        dimensions: loaded.dimensions,
    };
    let image_id = loaded.image.id();
    let on_mouse_down: ImageMouseDownAction = {
        let app = app.clone();
        let lightbox = lightbox.clone();
        Rc::new(move |event, window, cx| {
            let _ = app.update(cx, |view, cx| {
                view.handle_image_mouse_down(
                    image_id,
                    event.click_count,
                    event.position,
                    lightbox.clone(),
                    window,
                    cx,
                );
            });
        })
    };
    let on_preview: UiAction = {
        let app = app.clone();
        Rc::new(move |window, cx| {
            let _ = app.update(cx, |view, cx| {
                view.open_image_lightbox(lightbox.clone(), window, cx);
            });
        })
    };
    (on_mouse_down, on_preview)
}

fn render_remote_image(
    req: &ImageRenderRequest,
    ctx: &AttachmentContext,
    theme: &MarkdownTheme,
) -> AnyElement {
    let url = req.target.clone();
    let id = req.id_index;
    let state = ctx.remote.get(&url).cloned();
    let loadable = validate_remote_url(&url).is_ok();
    let host = display_host(&url).unwrap_or("远程地址").to_string();
    let title = if !req.alt.trim().is_empty() {
        req.alt.trim().to_string()
    } else {
        display_file_name(&url).unwrap_or(&url).to_string()
    };

    let load_action: UiAction = {
        let app = ctx.app.clone();
        let url = url.clone();
        Rc::new(move |_window, cx| {
            let _ = app.update(cx, |view, cx| view.load_remote_image_once(url.clone(), cx));
        })
    };
    let open_action: UiAction = {
        let url = url.clone();
        Rc::new(move |_window, cx| cx.open_url(&url))
    };

    let mut menu = RemoteMenu {
        url: url.clone(),
        app: ctx.app.clone(),
        auto_remote: ctx.auto_remote,
        preview: None,
        load_label: match &state {
            None if loadable => Some("加载此图片"),
            Some(CachedImageState::Failed(_) | CachedImageState::Evicted) if loadable => {
                Some("重新加载此图片")
            }
            _ => None,
        },
    };

    let body: Stateful<Div> = match &state {
        Some(CachedImageState::Loaded(loaded)) => {
            let lightbox_title = lightbox_image_title(&req.alt, &req.target, true);
            let (on_mouse_down, on_preview) =
                make_image_lightbox_handlers(&ctx.app, loaded, lightbox_title);
            menu.preview = Some(on_preview.clone());
            image_frame(
                id,
                loaded,
                image_caption(req),
                theme,
                on_mouse_down,
                on_preview,
            )
        }
        Some(CachedImageState::Loading(_)) => status_card(
            ("md-remote-img", id),
            theme,
            theme.text_muted,
            title,
            format!("{host} · 正在加载远程图片…"),
            vec![CardAction::icon(
                "md-remote-open",
                WeftleafIcon::ExternalLink,
                "在浏览器中打开",
                open_action,
            )],
            id,
        ),
        Some(CachedImageState::Failed(reason)) => status_card(
            ("md-remote-img", id),
            theme,
            theme.text_muted,
            title,
            format!("{host} · 加载失败：{reason}"),
            vec![
                CardAction::text("md-remote-retry", "重试", false, load_action),
                CardAction::icon(
                    "md-remote-open",
                    WeftleafIcon::ExternalLink,
                    "在浏览器中打开",
                    open_action,
                ),
            ],
            id,
        ),
        Some(CachedImageState::Evicted) => status_card(
            ("md-remote-img", id),
            theme,
            theme.text_muted,
            title,
            format!("{host} · 已释放以控制内存占用"),
            vec![CardAction::text(
                "md-remote-retry",
                "重新加载",
                false,
                load_action,
            )],
            id,
        ),
        None => {
            let (subtitle, mut actions) = if loadable {
                (
                    format!("{host} · 远程图片未加载（隐私保护），可右键选择加载"),
                    vec![CardAction::text(
                        "md-remote-load",
                        "加载图片",
                        true,
                        load_action,
                    )],
                )
            } else {
                (format!("{host} · 仅支持预览 http / https 图片"), Vec::new())
            };
            actions.push(CardAction::icon(
                "md-remote-open",
                WeftleafIcon::ExternalLink,
                "在浏览器中打开",
                open_action,
            ));
            status_card(
                ("md-remote-img", id),
                theme,
                theme.text_muted,
                title,
                subtitle,
                actions,
                id,
            )
        }
    };

    body.context_menu(move |popup, _window, _cx| menu.build(popup))
        .into_any_element()
}

fn render_local_image(
    req: &ImageRenderRequest,
    ctx: &AttachmentContext,
    theme: &MarkdownTheme,
) -> AnyElement {
    let id = req.id_index;
    let target = req.target.clone();
    let state = ctx.local.get(&target).cloned();
    let title = image_caption(req).unwrap_or_else(|| target.clone());

    let reload_action: UiAction = {
        let app = ctx.app.clone();
        let (vault_id, from, target) = (ctx.vault_id, ctx.from_rel.clone(), target.clone());
        Rc::new(move |_window, cx| {
            let _ = app.update(cx, |view, cx| {
                view.reload_local_image(vault_id, from.clone(), target.clone(), cx);
            });
        })
    };

    let mut menu = LocalMenu {
        copy_text: target.clone(),
        preview: None,
        open: None,
        reload: None,
        app: ctx.app.clone(),
    };

    let body: Stateful<Div> = match &state {
        Some(CachedImageState::Loaded(loaded)) => {
            let open = loaded.relative_path.clone().map(|rel| {
                menu.copy_text = rel.clone();
                let app = ctx.app.clone();
                Rc::new(move |window: &mut Window, cx: &mut App| {
                    let _ = app.update(cx, |view, cx| {
                        view.request_open_path(rel.clone(), None, true, window, cx);
                    });
                }) as UiAction
            });
            menu.open = open;
            let lightbox_title = lightbox_image_title(&req.alt, &req.target, false);
            let (on_mouse_down, on_preview) =
                make_image_lightbox_handlers(&ctx.app, loaded, lightbox_title);
            menu.preview = Some(on_preview.clone());
            image_frame(
                id,
                loaded,
                image_caption(req),
                theme,
                on_mouse_down,
                on_preview,
            )
        }
        Some(CachedImageState::Loading(_)) => status_card(
            ("md-local-img", id),
            theme,
            theme.text_muted,
            title,
            "正在读取本地图片…".to_string(),
            Vec::new(),
            id,
        ),
        Some(CachedImageState::Failed(reason)) => {
            menu.reload = Some(reload_action.clone());
            status_card(
                ("md-local-img", id),
                theme,
                theme.text_muted,
                title,
                format!("本地图片暂不可预览：{reason}"),
                vec![CardAction::text(
                    "md-local-retry",
                    "重试",
                    false,
                    reload_action,
                )],
                id,
            )
        }
        Some(CachedImageState::Evicted) => {
            menu.reload = Some(reload_action.clone());
            status_card(
                ("md-local-img", id),
                theme,
                theme.text_muted,
                title,
                "已释放以控制内存占用（16 MiB 上限）".to_string(),
                vec![CardAction::text(
                    "md-local-retry",
                    "重新加载",
                    false,
                    reload_action,
                )],
                id,
            )
        }
        None => status_card(
            ("md-local-img", id),
            theme,
            theme.text_muted,
            if req.is_wiki_embed {
                format!("![[{target}]]")
            } else {
                title
            },
            if is_image_path(&target) {
                "等待加载本地图片…".to_string()
            } else {
                "该嵌入内容暂不支持内联预览".to_string()
            },
            Vec::new(),
            id,
        ),
    };

    body.context_menu(move |popup, _window, _cx| menu.build(popup))
        .into_any_element()
}

/// Computes `(max_width, max_height, aspect_ratio)` for an inline preview image so it displays at
/// natural size while capping height at [`MAX_INLINE_IMAGE_HEIGHT`] and preserving aspect ratio.
fn inline_image_bounds(dims: ImageDimensions) -> (f32, f32, f32) {
    let ratio = dims.width as f32 / dims.height as f32;
    let cap_w = (dims.width as f32)
        .min(MAX_INLINE_IMAGE_HEIGHT * ratio)
        .max(1.0);
    let cap_h = (cap_w / ratio).clamp(1.0, MAX_INLINE_IMAGE_HEIGHT);
    (cap_w, cap_h, ratio)
}

/// Borderless inline picture: natural size up to the reading width (aspect ratio preserved, tall
/// images capped at [`MAX_INLINE_IMAGE_HEIGHT`]), soft rounded corners, hairline + accent ring on
/// hover, optional muted caption, double-click and hover zoom button for full-window lightbox preview.
fn image_frame(
    id: usize,
    loaded: &LoadedImage,
    caption: Option<String>,
    theme: &MarkdownTheme,
    on_mouse_down: ImageMouseDownAction,
    on_preview: UiAction,
) -> Stateful<Div> {
    let ring = theme.link.opacity(0.6);
    let hairline = theme.border.opacity(0.55);
    let fallback_color = theme.text_muted;
    let zoom_bg = theme.bg.opacity(0.90);
    let zoom_hover_bg = theme.surface_subtle;
    let zoom_border = theme.border;
    let zoom_fg = theme.text_primary;

    let mut picture = img(ImageSource::Image(Arc::clone(&loaded.image)))
        .id(("md-img", id))
        .rounded(radius::MD)
        .with_fallback(move || {
            div()
                .px(px(12.0))
                .py(px(10.0))
                .text_size(px(12.5))
                .text_color(fallback_color)
                .child("图片解码失败")
                .into_any_element()
        });

    let mut frame = div()
        .id(("md-img-frame", id))
        .group(IMAGE_FRAME_GROUP)
        .relative()
        .flex_none()
        .max_w(relative(1.0))
        .rounded(radius::MD);

    let mut has_known_dimensions = false;
    match loaded.dimensions {
        Some(dims) if dims.width > 0 && dims.height > 0 => {
            has_known_dimensions = true;
            let (cap_w, cap_h, ratio) = inline_image_bounds(dims);
            frame = frame
                .w_full()
                .max_w(px(cap_w))
                .max_h(px(cap_h))
                .aspect_ratio(ratio);
            picture = picture.size_full();
        }
        _ => {
            picture = picture
                .max_w(relative(1.0))
                .max_h(px(MAX_INLINE_IMAGE_HEIGHT))
                .object_fit(ObjectFit::Contain);
        }
    }

    let zoom_button = div()
        .id(("md-img-zoom-btn", id))
        .absolute()
        .top(px(8.0))
        .right(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .rounded(radius::SM)
        .bg(zoom_bg)
        .border_1()
        .border_color(zoom_border)
        .text_color(zoom_fg)
        .cursor_pointer()
        .opacity(0.0)
        .group_hover(IMAGE_FRAME_GROUP, |s| s.opacity(1.0))
        .hover(move |s| s.bg(zoom_hover_bg))
        .tooltip(|window, cx| Tooltip::new("放大预览（或双击图片）").build(window, cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_preview(window, cx);
        })
        .child(sized_icon(WeftleafIcon::ZoomIn, 15.0));

    frame = frame
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            on_mouse_down(event, window, cx);
        })
        .child(picture)
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .rounded(radius::MD)
                .border_1()
                .border_color(hairline)
                .group_hover(IMAGE_FRAME_GROUP, move |s| s.border_color(ring)),
        )
        .child(zoom_button);

    // Wrap aspect-ratio frames in a Block container so taffy computes the frame height after
    // clamping `w_full()` by `max_w`/`max_h`. Directly placing a `w_full().max_w(...).aspect_ratio`
    // item inside a `flex_col` lets taffy 0.15 size the flex container from the unclamped
    // `flex_basis = container_width / ratio`, leaving a large empty gap below the caption.
    let frame_slot = if has_known_dimensions {
        div().w_full().flex_none().child(frame).into_any_element()
    } else {
        frame.into_any_element()
    };

    div()
        .id(("md-img-wrap", id))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(6.0))
        .w_full()
        .my(px(6.0))
        .child(frame_slot)
        .when_some(caption, |el, caption| {
            el.child(
                div()
                    .max_w(relative(1.0))
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(caption),
            )
        })
}

struct CardAction {
    id: &'static str,
    label: Option<&'static str>,
    icon: Option<(WeftleafIcon, &'static str)>,
    primary: bool,
    on_click: UiAction,
}

impl CardAction {
    fn text(id: &'static str, label: &'static str, primary: bool, on_click: UiAction) -> Self {
        Self {
            id,
            label: Some(label),
            icon: None,
            primary,
            on_click,
        }
    }

    fn icon(
        id: &'static str,
        icon: WeftleafIcon,
        tooltip: &'static str,
        on_click: UiAction,
    ) -> Self {
        Self {
            id,
            label: None,
            icon: Some((icon, tooltip)),
            primary: false,
            on_click,
        }
    }

    fn render(self, id_index: usize, theme: &MarkdownTheme) -> AnyElement {
        let on_click = self.on_click;
        if let (None, Some((icon, tooltip))) = (self.label, self.icon) {
            return compact_icon_button((self.id, id_index), icon, tooltip)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_click(window, cx);
                })
                .into_any_element();
        }
        let accent = theme.link;
        let hover_bg = if self.primary {
            accent.opacity(0.18)
        } else {
            theme.code_copy_hover_bg
        };
        div()
            .id((self.id, id_index))
            .flex_none()
            .flex()
            .items_center()
            .h(px(28.0))
            .px(px(11.0))
            .rounded(radius::SM)
            .text_size(px(12.5))
            .cursor_pointer()
            .when(self.primary, |el| {
                el.bg(accent.opacity(0.10)).text_color(accent)
            })
            .when(!self.primary, |el| {
                el.border_1()
                    .border_color(theme.border)
                    .text_color(theme.text_primary)
            })
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(window, cx);
            })
            .child(self.label.unwrap_or_default())
            .into_any_element()
    }
}

/// Compact inline object card used for every non-loaded image state.
fn status_card(
    id: (&'static str, usize),
    theme: &MarkdownTheme,
    icon_color: Hsla,
    title: String,
    subtitle: String,
    actions: Vec<CardAction>,
    id_index: usize,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .w_full()
        .max_w(px(STATUS_CARD_MAX_WIDTH))
        .my(px(4.0))
        .pl(px(10.0))
        .pr(px(8.0))
        .py(px(8.0))
        .rounded(radius::LG)
        .bg(theme.surface_subtle)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .flex_none()
                .size(px(36.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::MD)
                .bg(theme.bg)
                .border_1()
                .border_color(theme.border)
                .child(MdIcon::Image.render(18.0, icon_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(theme.text_muted)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .children(
            actions
                .into_iter()
                .map(|action| action.render(id_index, theme)),
        )
}

/// Right-click menu for remote images.
struct RemoteMenu {
    url: String,
    app: WeakEntity<WeftleafApp>,
    auto_remote: bool,
    preview: Option<UiAction>,
    load_label: Option<&'static str>,
}

impl RemoteMenu {
    fn build(&self, mut popup: PopupMenu) -> PopupMenu {
        if let Some(preview) = self.preview.clone() {
            popup = popup.item(
                PopupMenuItem::new("放大预览")
                    .icon(sized_icon(WeftleafIcon::ZoomIn, 14.0))
                    .on_click(move |_, window, cx| preview(window, cx)),
            );
        }
        if let Some(label) = self.load_label {
            let app = self.app.clone();
            let url = self.url.clone();
            popup = popup.item(
                PopupMenuItem::new(label)
                    .icon(sized_icon(WeftleafIcon::Eye, 14.0))
                    .on_click(move |_, _window, cx| {
                        let _ =
                            app.update(cx, |view, cx| view.load_remote_image_once(url.clone(), cx));
                    }),
            );
        }
        let app = self.app.clone();
        let enabled = !self.auto_remote;
        popup = popup
            .item(
                PopupMenuItem::new("始终自动加载远程图片")
                    .checked(self.auto_remote)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.set_remote_image_autoload(enabled, window, cx);
                        });
                    }),
            )
            .separator();
        let url = self.url.clone();
        popup = popup.item(
            PopupMenuItem::new("在浏览器中打开")
                .icon(sized_icon(WeftleafIcon::ExternalLink, 14.0))
                .on_click(move |_, _window, cx| cx.open_url(&url)),
        );
        let url = self.url.clone();
        let app = self.app.clone();
        popup.item(
            PopupMenuItem::new("复制图片地址")
                .icon(sized_icon(WeftleafIcon::Copy, 14.0))
                .on_click(move |_, _window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    let _ = &app;
                }),
        )
    }
}

/// Right-click menu for local attachments.
struct LocalMenu {
    copy_text: String,
    preview: Option<UiAction>,
    open: Option<UiAction>,
    reload: Option<UiAction>,
    app: WeakEntity<WeftleafApp>,
}

impl LocalMenu {
    fn build(&self, mut popup: PopupMenu) -> PopupMenu {
        if let Some(preview) = self.preview.clone() {
            popup = popup.item(
                PopupMenuItem::new("放大预览")
                    .icon(sized_icon(WeftleafIcon::ZoomIn, 14.0))
                    .on_click(move |_, window, cx| preview(window, cx)),
            );
        }
        if let Some(open) = self.open.clone() {
            popup = popup.item(
                PopupMenuItem::new("在新标签页打开")
                    .icon(sized_icon(WeftleafIcon::Maximize, 14.0))
                    .on_click(move |_, window, cx| open(window, cx)),
            );
        }
        if let Some(reload) = self.reload.clone() {
            popup = popup.item(
                PopupMenuItem::new("重新加载")
                    .icon(sized_icon(WeftleafIcon::RotateCw, 14.0))
                    .on_click(move |_, window, cx| reload(window, cx)),
            );
        }
        let text = self.copy_text.clone();
        let app = self.app.clone();
        popup.item(
            PopupMenuItem::new("复制图片路径")
                .icon(sized_icon(WeftleafIcon::Copy, 14.0))
                .on_click(move |_, _window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    let _ = &app;
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(len: usize) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.resize(len, 0);
        bytes
    }

    fn remote(n: usize) -> ImageKey {
        ImageKey::Remote(format!("https://example.com/{n}.png"))
    }

    #[test]
    fn stale_tokens_are_ignored_after_retry_or_clear() {
        let mut cache = ImageCache::default();
        let key = remote(1);
        let first = cache.begin_load(key.clone());
        let second = cache.begin_load(key.clone());
        cache.finish_loaded(
            &key,
            first,
            LocalImageFormat::Png,
            png_bytes(64),
            None,
            None,
        );
        assert!(matches!(cache.get(&key), Some(CachedImageState::Loading(t)) if *t == second));

        cache.clear();
        cache.finish_failed(&key, second, "late".to_string());
        assert!(
            cache.get(&key).is_none(),
            "completion after clear must not resurrect state"
        );
    }

    #[test]
    fn over_budget_entries_become_evicted_markers_and_are_not_reloaded() {
        let mut cache = ImageCache::default();
        let chunk = 6 * 1024 * 1024;
        for n in 0..3 {
            let key = remote(n);
            let token = cache.begin_load(key.clone());
            cache.finish_loaded(
                &key,
                token,
                LocalImageFormat::Png,
                png_bytes(chunk),
                None,
                None,
            );
        }
        assert!(cache.total_bytes() <= MAX_IMAGE_CACHE_BYTES);
        assert!(matches!(
            cache.get(&remote(0)),
            Some(CachedImageState::Evicted)
        ));
        assert!(matches!(
            cache.get(&remote(2)),
            Some(CachedImageState::Loaded(_))
        ));

        cache.forget(&remote(0));
        assert!(cache.get(&remote(0)).is_none());
    }

    #[test]
    fn touch_protects_recently_rendered_images_from_eviction() {
        let mut cache = ImageCache::default();
        let chunk = 6 * 1024 * 1024;
        for n in 0..2 {
            let key = remote(n);
            let token = cache.begin_load(key.clone());
            cache.finish_loaded(
                &key,
                token,
                LocalImageFormat::Png,
                png_bytes(chunk),
                None,
                None,
            );
        }
        cache.touch(&remote(0));
        let key = remote(2);
        let token = cache.begin_load(key.clone());
        cache.finish_loaded(
            &key,
            token,
            LocalImageFormat::Png,
            png_bytes(chunk),
            None,
            None,
        );
        assert!(matches!(
            cache.get(&remote(0)),
            Some(CachedImageState::Loaded(_))
        ));
        assert!(matches!(
            cache.get(&remote(1)),
            Some(CachedImageState::Evicted)
        ));
    }

    #[test]
    fn caption_skips_alt_that_repeats_target_or_file_name() {
        let req = |target: &str, alt: &str| ImageRenderRequest {
            id_index: 1,
            target: target.to_string(),
            alt: alt.to_string(),
            is_remote: false,
            is_wiki_embed: false,
        };
        assert_eq!(image_caption(&req("assets/a.png", "")), None);
        assert_eq!(image_caption(&req("assets/a.png", "a.png")), None);
        assert_eq!(image_caption(&req("assets/a.png", "assets/a.png")), None);
        assert_eq!(
            image_caption(&req("assets/a.png", "笺织标识")),
            Some("笺织标识".to_string())
        );
    }

    #[test]
    fn inline_image_bounds_preserve_aspect_ratio_and_cap_height() {
        let (w, h, ratio) = inline_image_bounds(ImageDimensions {
            width: 256,
            height: 256,
        });
        assert_eq!((w, h, ratio), (256.0, 256.0, 1.0));

        let (w, h, ratio) = inline_image_bounds(ImageDimensions {
            width: 200,
            height: 1120,
        });
        assert!((w - 100.0).abs() < 0.01);
        assert!((h - MAX_INLINE_IMAGE_HEIGHT).abs() < 0.01);
        assert!((ratio - (200.0 / 1120.0)).abs() < 0.0001);

        let (w, h, ratio) = inline_image_bounds(ImageDimensions {
            width: 1200,
            height: 600,
        });
        assert!((w - 1120.0).abs() < 0.01);
        assert!((h - MAX_INLINE_IMAGE_HEIGHT).abs() < 0.01);
        assert!((ratio - 2.0).abs() < 0.0001);
    }

    #[test]
    fn lightbox_title_prefers_alt_and_falls_back_to_file_name() {
        assert_eq!(
            lightbox_image_title(
                "  图1 4 kHz RC 低通滤波器设计波特图对比  ",
                "assets/bode.png",
                false
            ),
            "图1 4 kHz RC 低通滤波器设计波特图对比"
        );
        assert_eq!(
            lightbox_image_title("", "assets/charts/bode.png", false),
            "bode.png"
        );
        assert_eq!(
            lightbox_image_title("", "https://example.com/img/plot.png?w=800", true),
            "plot.png"
        );
    }

    #[test]
    fn double_click_detector_honors_native_count_and_fallback_window() {
        let t0 = Instant::now();
        assert!(is_image_double_click(2, 42, (100.0, 100.0), t0, None));
        let t_fast = t0 + std::time::Duration::from_millis(220);
        assert!(is_image_double_click(
            1,
            42,
            (103.0, 104.0),
            t_fast,
            Some((t0, (100.0, 100.0), 42))
        ));
        let t_slow = t0 + std::time::Duration::from_millis(700);
        assert!(!is_image_double_click(
            1,
            42,
            (100.0, 100.0),
            t_slow,
            Some((t0, (100.0, 100.0), 42))
        ));
        assert!(!is_image_double_click(
            1,
            42,
            (130.0, 100.0),
            t_fast,
            Some((t0, (100.0, 100.0), 42))
        ));
        assert!(!is_image_double_click(
            1,
            99,
            (100.0, 100.0),
            t_fast,
            Some((t0, (100.0, 100.0), 42))
        ));
    }

    #[test]
    fn display_title_always_uses_file_stem_independently_of_body() {
        assert_eq!(
            compute_display_title("未命名.md").as_deref(),
            Some("未命名")
        );
        assert_eq!(
            compute_display_title("notes/设计文档.md").as_deref(),
            Some("设计文档")
        );
        assert_eq!(
            compute_display_title("notes/guide.markdown").as_deref(),
            Some("guide")
        );
        assert_eq!(compute_display_title(".md"), None);
    }
}
