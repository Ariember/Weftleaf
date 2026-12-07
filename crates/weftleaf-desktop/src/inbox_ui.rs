//! Desktop Offline Fleeting-Thought Inbox (`离线闪念收件箱`, `CLOUD_SYNC_SPEC` §07.3).
//!
//! Features:
//! - Instant offline capture writing clean source-first `.md` + lossless original attachments
//!   into `<inbox_folder>` (`Inbox` by default) via `weftleafd`.
//! - Clipboard screenshot / copied image paste (`Ctrl+V`) & native file picker attachment staging.
//! - Stable per-draft `OperationId` for crash-safe idempotent retry; `Ctrl+Enter` fast submit
//!   (respecting IME composition so CJK input is never interrupted).
//! - Built-in recent inbox feed (`最近闪念`) so fleeting thoughts can be browsed or opened into
//!   the main workspace right from the same overlay.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use weftleaf_core::{
    CaptureQuickNoteRequest, DEFAULT_INBOX_FOLDER, InboxNoteSummary, ListInboxNotesRequest,
    LocalImageFormat, MAX_IMPORT_SOURCES, MAX_QUICK_NOTE_INLINE_IMAGES, OperationId,
    QuickNoteInlineImage, SyncStateKind, VaultKind, format_file_size, format_keystroke_compact,
    is_image_path, normalize_inbox_folder,
};

use crate::ai_bindings_ui::format_relative_time_zh;
use crate::icons::{WeftleafIcon, icon_size, labeled_icon_button, sized_icon};
use crate::image_paste::{
    PreparedPasteImage, extract_clipboard_image_payload, prepare_clipboard_payload,
};
use crate::memory_ui::WorkspaceDomain;
use crate::settings_panel::pill_badge;
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::ui::elevation;
use crate::view_models::ActiveOverlay;
use crate::views::WeftleafApp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuickCaptureTab {
    #[default]
    Capture,
    Recent,
}

#[derive(Debug, Clone)]
pub enum StagedQuickAttachment {
    FilePath {
        path: PathBuf,
        name: String,
        size_bytes: u64,
        is_image: bool,
    },
    ClipboardImage {
        bytes: Vec<u8>,
        format: LocalImageFormat,
        name: String,
    },
}

impl StagedQuickAttachment {
    pub fn display_name(&self) -> &str {
        match self {
            Self::FilePath { name, .. } | Self::ClipboardImage { name, .. } => name,
        }
    }

    pub fn byte_len(&self) -> u64 {
        match self {
            Self::FilePath { size_bytes, .. } => *size_bytes,
            Self::ClipboardImage { bytes, .. } => bytes.len() as u64,
        }
    }

    pub fn is_image(&self) -> bool {
        match self {
            Self::FilePath { is_image, .. } => *is_image,
            Self::ClipboardImage { .. } => true,
        }
    }
}

/// UI state owned by [`WeftleafApp`] for the Desktop Offline Fleeting-Thought Inbox overlay.
pub struct QuickCaptureUiState {
    pub tab: QuickCaptureTab,
    pub body_input: Entity<TextareaState>,
    pub title_input: Entity<InputState>,
    pub tags_input: Entity<InputState>,
    pub url_input: Entity<InputState>,
    pub show_meta_fields: bool,
    pub staged_attachments: Vec<StagedQuickAttachment>,
    pub pending_op_id: OperationId,
    pub inbox_notes: Vec<InboxNoteSummary>,
    pub inbox_total_count: usize,
    pub inbox_folder_resolved: String,
    pub loading_inbox: bool,
    pub submitting: bool,
    pub error_message: Option<String>,
    pub notice_message: Option<String>,
}

impl QuickCaptureUiState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(
                    "记下此刻的闪念、摘录或待办…（支持 Ctrl+V 直接粘贴原图，Ctrl+Enter 立即落盘）",
                )
                .soft_wrap(true)
                .rows(6)
        });
        let title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选标题（留空则自动取首行与时间戳）")
        });
        let tags_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("标签，用逗号或空格分隔（如 灵感, 阅读）")
        });
        let url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("可选来源链接（https://...）"));

        Self {
            tab: QuickCaptureTab::Capture,
            body_input,
            title_input,
            tags_input,
            url_input,
            show_meta_fields: false,
            staged_attachments: Vec::new(),
            pending_op_id: OperationId::new(),
            inbox_notes: Vec::new(),
            inbox_total_count: 0,
            inbox_folder_resolved: DEFAULT_INBOX_FOLDER.to_string(),
            loading_inbox: false,
            submitting: false,
            error_message: None,
            notice_message: None,
        }
    }

    pub fn clear_for_vault_switch(&mut self) {
        self.inbox_notes.clear();
        self.inbox_total_count = 0;
        self.error_message = None;
        self.notice_message = None;
    }

    pub fn reset_draft(&mut self, window: &mut Window, cx: &mut Context<WeftleafApp>) {
        self.body_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.title_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.tags_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.url_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.staged_attachments.clear();
        self.pending_op_id = OperationId::new();
    }

    pub fn is_ime_composing(&self, cx: &Context<WeftleafApp>) -> bool {
        self.body_input.read(cx).is_composing()
            || self.title_input.read(cx).is_composing()
            || self.tags_input.read(cx).is_composing()
            || self.url_input.read(cx).is_composing()
    }
}

/// Parses comma-, Chinese-comma-, or whitespace-separated tag tokens into clean tag strings.
pub fn parse_quick_note_tag_input(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c == '，' || c == '、' || c.is_whitespace())
        .map(|s| s.trim().trim_start_matches('#').trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

impl WeftleafApp {
    /// Focuses the quick-capture body textarea (used when launched with `--quick-capture`).
    pub(crate) fn focus_quick_capture_body(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.quick_capture.body_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// Opens (or toggles closed) the Desktop Offline Fleeting-Thought Inbox overlay.
    pub(crate) fn open_quick_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.active_overlay, Some(ActiveOverlay::QuickCapture)) {
            self.close_active_overlay(window, cx);
            return;
        }
        self.dismiss_inline_block_edit();
        self.vault_switcher_open = false;
        self.quick_capture.tab = QuickCaptureTab::Capture;
        self.quick_capture.error_message = None;
        self.quick_capture.inbox_folder_resolved =
            normalize_inbox_folder(&self.user_config.inbox_folder);
        self.active_overlay = Some(ActiveOverlay::QuickCapture);

        let body_focus = self.quick_capture.body_input.read(cx).focus_handle(cx);
        window.focus(&body_focus, cx);

        self.refresh_inbox_notes(cx);
        cx.notify();
    }

    /// Loads recent fleeting-thought notes from the active Notes vault's inbox folder.
    pub(crate) fn refresh_inbox_notes(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault.as_ref() else {
            self.quick_capture.clear_for_vault_switch();
            return;
        };
        if vault.kind != VaultKind::Notes {
            self.quick_capture.inbox_notes.clear();
            self.quick_capture.inbox_total_count = 0;
            return;
        }
        let vault_id = vault.vault_id;
        let inbox_folder = normalize_inbox_folder(&self.user_config.inbox_folder);
        self.quick_capture.inbox_folder_resolved = inbox_folder.clone();
        self.quick_capture.loading_inbox = true;
        self.latest_inbox_seq = self.latest_inbox_seq.saturating_add(1);
        let seq = self.latest_inbox_seq;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let res = client
                .list_inbox_notes(ListInboxNotesRequest {
                    vault_id,
                    inbox_folder: Some(inbox_folder),
                    limit: Some(50),
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.latest_inbox_seq != seq
                    || view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id)
                {
                    return;
                }
                view.quick_capture.loading_inbox = false;
                match res {
                    Ok(page) => {
                        view.quick_capture.inbox_folder_resolved = page.inbox_folder;
                        view.quick_capture.inbox_notes = page.notes;
                        view.quick_capture.inbox_total_count = page.total_count;
                    }
                    Err(err) => {
                        view.quick_capture.error_message =
                            Some(format!("读取收件箱列表失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._inbox_list_task = Some(task);
    }

    /// Handles `Ctrl+V` inside the quick-capture textarea to stage pasted screenshots or image files.
    pub(crate) fn handle_quick_capture_paste(
        &mut self,
        clipboard: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(payload) = extract_clipboard_image_payload(clipboard) else {
            return false;
        };
        let inline_count = self
            .quick_capture
            .staged_attachments
            .iter()
            .filter(|a| matches!(a, StagedQuickAttachment::ClipboardImage { .. }))
            .count();
        if inline_count >= MAX_QUICK_NOTE_INLINE_IMAGES {
            self.quick_capture.error_message = Some(format!(
                "单次闪念最多支持粘贴 {MAX_QUICK_NOTE_INLINE_IMAGES} 张剪贴板图片"
            ));
            cx.notify();
            return true;
        }

        self.quick_capture.error_message = None;
        let task = cx.spawn_in(window, async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move { prepare_clipboard_payload(payload) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match prepared {
                    Ok(images) => view.stage_prepared_clipboard_images(images),
                    Err(err) => {
                        view.quick_capture.error_message = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._inbox_paste_task = Some(task);
        true
    }

    fn stage_prepared_clipboard_images(&mut self, images: Vec<PreparedPasteImage>) {
        for img in images {
            let inline_count = self
                .quick_capture
                .staged_attachments
                .iter()
                .filter(|a| matches!(a, StagedQuickAttachment::ClipboardImage { .. }))
                .count();
            if inline_count >= MAX_QUICK_NOTE_INLINE_IMAGES {
                self.quick_capture.error_message = Some(format!(
                    "已达剪贴板图片数量上限（{MAX_QUICK_NOTE_INLINE_IMAGES} 张），超出部分已跳过"
                ));
                break;
            }
            let name = img.suggested_name.unwrap_or_else(|| {
                format!("剪贴板原图-{}.{}", inline_count + 1, img.format.extension())
            });
            self.quick_capture
                .staged_attachments
                .push(StagedQuickAttachment::ClipboardImage {
                    bytes: img.bytes,
                    format: img.format,
                    name,
                });
        }
    }

    /// Opens a native file picker to attach lossless original files/images to the current fleeting note.
    pub(crate) fn prompt_quick_capture_attachments(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要附带到闪念的原图或附件文件".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let staged_items: Vec<Result<StagedQuickAttachment, String>> = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let meta = std::fs::symlink_metadata(&path).map_err(|err| {
                                format!("无法读取文件 `{}`：{err}", path.display())
                            })?;
                            if meta.file_type().is_symlink() {
                                return Err(format!("拒绝附加符号链接 `{}`", path.display()));
                            }
                            if !meta.is_file() {
                                return Err(format!("`{}` 不是普通文件", path.display()));
                            }
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "attachment".to_string());
                            let is_image = is_image_path(&name);
                            Ok(StagedQuickAttachment::FilePath {
                                path,
                                name,
                                size_bytes: meta.len(),
                                is_image,
                            })
                        })
                        .collect()
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                let mut file_count = view
                    .quick_capture
                    .staged_attachments
                    .iter()
                    .filter(|a| matches!(a, StagedQuickAttachment::FilePath { .. }))
                    .count();
                for item in staged_items {
                    match item {
                        Ok(att) => {
                            if file_count >= MAX_IMPORT_SOURCES {
                                view.quick_capture.error_message = Some(format!(
                                    "单次闪念最多支持导入 {MAX_IMPORT_SOURCES} 个本地附件"
                                ));
                                break;
                            }
                            file_count += 1;
                            view.quick_capture.staged_attachments.push(att);
                        }
                        Err(err) => {
                            view.quick_capture.error_message = Some(err);
                        }
                    }
                }
                cx.notify();
            });
        });
        self._picker_task = Some(task);
    }

    /// Commits the current fleeting-thought draft offline to `<inbox_folder>` via `weftleafd`.
    pub(crate) fn submit_quick_capture(
        &mut self,
        open_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_capture.submitting {
            return;
        }
        if self.quick_capture.is_ime_composing(cx) {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            self.quick_capture.error_message =
                Some("请先打开或创建一个笔记库，再记录离线闪念。".to_string());
            cx.notify();
            return;
        };
        if vault.kind != VaultKind::Notes {
            self.quick_capture.error_message =
                Some("离线闪念仅支持保存到「笔记域」笔记库，请先切换回笔记域。".to_string());
            cx.notify();
            return;
        }

        let text = self.quick_capture.body_input.read(cx).value().to_string();
        let title_raw = self.quick_capture.title_input.read(cx).value().to_string();
        let title = {
            let t = title_raw.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        let url_raw = self.quick_capture.url_input.read(cx).value().to_string();
        let source_url = {
            let u = url_raw.trim();
            (!u.is_empty()).then(|| u.to_string())
        };
        let tags = parse_quick_note_tag_input(&self.quick_capture.tags_input.read(cx).value());

        let mut attachment_paths = Vec::new();
        let mut inline_images = Vec::new();
        for staged in &self.quick_capture.staged_attachments {
            match staged {
                StagedQuickAttachment::FilePath { path, .. } => {
                    attachment_paths.push(path.to_string_lossy().into_owned());
                }
                StagedQuickAttachment::ClipboardImage {
                    bytes,
                    format,
                    name,
                } => {
                    inline_images.push(QuickNoteInlineImage {
                        bytes: bytes.clone(),
                        format: *format,
                        suggested_name: Some(name.clone()),
                    });
                }
            }
        }

        if text.trim().is_empty()
            && source_url.is_none()
            && attachment_paths.is_empty()
            && inline_images.is_empty()
        {
            self.quick_capture.error_message =
                Some("请输入闪念正文、来源链接，或粘贴/添加至少一个附件。".to_string());
            cx.notify();
            return;
        }

        let vault_id = vault.vault_id;
        let inbox_folder = normalize_inbox_folder(&self.user_config.inbox_folder);
        let operation_id = self.quick_capture.pending_op_id;
        let req = CaptureQuickNoteRequest {
            vault_id,
            inbox_folder,
            title,
            text,
            source_url,
            tags,
            attachment_paths,
            inline_images,
            operation_id,
        };

        self.quick_capture.submitting = true;
        self.quick_capture.error_message = None;
        self.quick_capture.notice_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.capture_quick_note(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.quick_capture.submitting = false;
                match res {
                    Ok(captured) => {
                        let rel = captured.document.relative_path.clone();
                        let att_count = captured.imported_attachments.len();
                        let sync_bound = view
                            .sync_ui
                            .status
                            .as_ref()
                            .is_some_and(|st| st.bound && st.sync_enabled);
                        let sync_hint = if sync_bound {
                            "，已入队云同步"
                        } else {
                            "（离线本地落盘）"
                        };
                        let att_hint = if att_count > 0 {
                            format!("（含 {att_count} 个原图/附件）")
                        } else {
                            String::new()
                        };
                        view.quick_capture.reset_draft(window, cx);
                        view.quick_capture.notice_message =
                            Some(format!("已保存到 `{rel}`{att_hint}{sync_hint}"));
                        view.info_notice = view.quick_capture.notice_message.clone();
                        view.refresh_file_tree(window, cx);
                        view.refresh_inbox_notes(cx);
                        if sync_bound {
                            view.refresh_sync_status_lightweight(cx);
                        }
                        if open_after_save {
                            view.close_active_overlay(window, cx);
                            view.request_open_document_at_line(rel, None, true, window, cx);
                        } else {
                            let focus = view.quick_capture.body_input.read(cx).focus_handle(cx);
                            window.focus(&focus, cx);
                        }
                    }
                    Err(err) => {
                        view.quick_capture.error_message = Some(format!("保存闪念失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._inbox_submit_task = Some(task);
        cx.notify();
    }

    /// Checks `weftleafd` for any pending desktop activation intent (e.g. Windows global hotkey
    /// or tray menu "快速记录闪念…") and opens the overlay immediately when queued.
    pub(crate) fn poll_pending_desktop_intent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_popout || self._intent_poll_task.is_some() {
            return;
        }
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.take_pending_desktop_intent().await;
            let _ = this.update_in(cx, |view, window, cx| {
                view._intent_poll_task = None;
                if let Ok(Some(weftleaf_core::DesktopUiIntent::OpenQuickCapture)) = res {
                    if !matches!(view.active_overlay, Some(ActiveOverlay::QuickCapture)) {
                        if view.workspace_domain != WorkspaceDomain::Notes {
                            view.switch_workspace_domain(WorkspaceDomain::Notes, window, cx);
                        }
                        view.open_quick_capture(window, cx);
                    } else {
                        let focus = view.quick_capture.body_input.read(cx).focus_handle(cx);
                        window.focus(&focus, cx);
                    }
                }
            });
        });
        self._intent_poll_task = Some(task);
    }

    pub(crate) fn render_quick_capture_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_notes_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == VaultKind::Notes);
        let inbox_folder = &self.quick_capture.inbox_folder_resolved;
        let sync_badge = match self.sync_ui.status.as_ref() {
            Some(st) if st.bound && st.sync_enabled => {
                let text = match st.state {
                    SyncStateKind::Syncing => "离线可写 · 正在同步",
                    SyncStateKind::Idle => "离线可写 · 联网自动同步",
                    SyncStateKind::AuthRequired => "离线可写 · 同步凭据待刷新",
                    SyncStateKind::Error => "离线可写 · 断网自动排队",
                    _ => "离线可写 · 联网自动同步",
                };
                pill_badge(text, p.accent_soft, p.accent)
            }
            Some(st) if st.bound && !st.sync_enabled => {
                pill_badge("离线可写 · 云同步已暂停", p.selected_bg, p.text_secondary)
            }
            _ => pill_badge("离线可写 · 纯本地落盘", p.selected_bg, p.text_secondary),
        };
        let hotkey_hint = if self.user_config.global_quick_capture_enabled {
            format!(
                "全局热键 {}",
                format_keystroke_compact(&self.user_config.global_quick_capture_hotkey)
            )
        } else {
            "全局热键已关闭".to_string()
        };

        let active_tab = self.quick_capture.tab;
        let recent_count = self.quick_capture.inbox_total_count;

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(14.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        sized_icon(WeftleafIcon::SquarePen, icon_size::BUTTON_LABEL)
                            .text_color(p.accent),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("离线闪念收件箱"),
                    )
                    .child(pill_badge(
                        format!("{inbox_folder}/"),
                        p.hover_bg,
                        p.text_secondary,
                    ))
                    .child(sync_badge),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::new("qc-tab-capture")
                            .xsmall()
                            .when(active_tab == QuickCaptureTab::Capture, |b| b.primary())
                            .when(active_tab != QuickCaptureTab::Capture, |b| b.ghost())
                            .label("快速记录")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.quick_capture.tab = QuickCaptureTab::Capture;
                                let focus = view.quick_capture.body_input.read(cx).focus_handle(cx);
                                window.focus(&focus, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("qc-tab-recent")
                            .xsmall()
                            .when(active_tab == QuickCaptureTab::Recent, |b| b.primary())
                            .when(active_tab != QuickCaptureTab::Recent, |b| b.ghost())
                            .label(if recent_count > 0 {
                                format!("最近闪念 ({recent_count})")
                            } else {
                                "最近闪念".to_string()
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.quick_capture.tab = QuickCaptureTab::Recent;
                                view.refresh_inbox_notes(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("qc-close-btn")
                            .ghost()
                            .xsmall()
                            .icon(
                                sized_icon(WeftleafIcon::Close, icon_size::BUTTON_LABEL)
                                    .text_color(p.text_secondary),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            );

        let body_section: AnyElement = match active_tab {
            QuickCaptureTab::Capture => self.render_quick_capture_composer(has_notes_vault, p, cx),
            QuickCaptureTab::Recent => {
                self.render_quick_capture_recent_list(has_notes_vault, p, cx)
            }
        };

        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .px(px(20.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(p.border_subtle)
            .bg(p.sidebar_bg)
            .child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "{hotkey_hint} · Ctrl+Enter 保存 · Ctrl+Shift+Enter 保存并打开 · Esc 收起"
                    )),
            )
            .child(
                Button::new("qc-open-settings")
                    .ghost()
                    .xsmall()
                    .label("收件箱设置")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.active_overlay = Some(ActiveOverlay::Settings);
                        view.settings_section = crate::view_models::SettingsSection::FilesAndLinks;
                        let _ = window;
                        cx.notify();
                    })),
            );

        div()
            .id("quick-capture-card")
            .flex()
            .flex_col()
            .w(px(640.0))
            .max_w(px(720.0))
            .max_h(px(620.0))
            .rounded(radius::LG)
            .bg(p.panel_bg)
            .border_1()
            .border_color(p.border)
            .shadow(elevation::floating(&p))
            .overflow_hidden()
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if key == "enter"
                    && event.keystroke.modifiers.control
                    && !view.quick_capture.is_ime_composing(cx)
                {
                    let open_after = event.keystroke.modifiers.shift;
                    view.submit_quick_capture(open_after, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .child(body_section)
            .child(footer)
            .into_any_element()
    }

    fn render_quick_capture_composer(
        &self,
        has_notes_vault: bool,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak_for_paste = cx.entity().downgrade();
        let submitting = self.quick_capture.submitting;
        let show_meta = self.quick_capture.show_meta_fields;

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(16.0));

        if !has_notes_vault {
            col = col.child(
                div()
                    .p(px(12.0))
                    .rounded(radius::MD)
                    .bg(p.status_warn.opacity(0.12))
                    .border_1()
                    .border_color(p.status_warn.opacity(0.35))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_primary)
                    .child(if self.vault.is_none() {
                        "尚未打开本地笔记库。请先打开或创建一个笔记库后再记录离线闪念。"
                    } else {
                        "当前处于「记忆库域」。离线闪念保存至「笔记域」目录，请先切换到笔记域。"
                    }),
            );
        }

        if let Some(ref err) = self.quick_capture.error_message {
            col = col.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .bg(p.status_err.opacity(0.12))
                    .border_1()
                    .border_color(p.status_err.opacity(0.35))
                    .text_size(ui_rem(12.0))
                    .text_color(p.status_err)
                    .child(err.clone()),
            );
        }

        if let Some(ref notice) = self.quick_capture.notice_message {
            col = col.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .bg(p.accent_soft)
                    .border_1()
                    .border_color(p.accent.opacity(0.30))
                    .text_size(ui_rem(12.0))
                    .text_color(p.accent)
                    .child(notice.clone()),
            );
        }

        // Main multi-line textarea with clipboard image paste interception
        col = col.child(
            div()
                .w_full()
                .rounded(radius::MD)
                .border_1()
                .border_color(p.border)
                .bg(p.window_bg)
                .p(px(2.0))
                .child(
                    Textarea::new(&self.quick_capture.body_input)
                        .appearance(false)
                        .on_paste(move |clipboard, window, cx| {
                            weak_for_paste
                                .update(cx, |view, cx| {
                                    view.handle_quick_capture_paste(clipboard, window, cx)
                                })
                                .unwrap_or(false)
                        }),
                ),
        );

        // Optional metadata inputs (title, tags, source URL)
        if show_meta {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(radius::MD)
                    .bg(p.sidebar_bg)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(Input::new(&self.quick_capture.title_input).small())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.quick_capture.tags_input).small()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.quick_capture.url_input).small()),
                            ),
                    ),
            );
        }

        // Staged lossless attachments chips
        if !self.quick_capture.staged_attachments.is_empty() {
            let mut chips = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .items_center();
            for (idx, att) in self.quick_capture.staged_attachments.iter().enumerate() {
                let icon = if att.is_image() {
                    WeftleafIcon::FileImage
                } else {
                    WeftleafIcon::File
                };
                let label = format!(
                    "{} ({})",
                    att.display_name(),
                    format_file_size(att.byte_len())
                );
                chips = chips.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .pl(px(8.0))
                        .pr(px(4.0))
                        .py(px(3.0))
                        .rounded(radius::SM)
                        .bg(p.hover_bg)
                        .border_1()
                        .border_color(p.border_subtle)
                        .child(sized_icon(icon, icon_size::BADGE).text_color(p.accent))
                        .child(
                            div()
                                .text_size(ui_rem(11.5))
                                .text_color(p.text_primary)
                                .max_w(px(220.0))
                                .truncate()
                                .child(label),
                        )
                        .child(
                            Button::new(("qc-rm-att", idx))
                                .ghost()
                                .xsmall()
                                .icon(
                                    sized_icon(WeftleafIcon::Close, icon_size::BADGE)
                                        .text_color(p.text_secondary),
                                )
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if idx < view.quick_capture.staged_attachments.len() {
                                        view.quick_capture.staged_attachments.remove(idx);
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }
            col = col.child(chips);
        }

        // Action bar
        let action_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        labeled_icon_button(
                            "qc-add-attach",
                            WeftleafIcon::FileImage,
                            "添加原图 / 附件",
                            icon_size::BUTTON_LABEL,
                            false,
                        )
                        .small()
                        .ghost()
                        .disabled(!has_notes_vault || submitting)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.prompt_quick_capture_attachments(window, cx);
                        })),
                    )
                    .child(
                        labeled_icon_button(
                            "qc-toggle-meta",
                            WeftleafIcon::Tag,
                            if show_meta {
                                "收起标题/标签/来源"
                            } else {
                                "标题 / 标签 / 来源"
                            },
                            icon_size::BUTTON_LABEL,
                            false,
                        )
                        .small()
                        .ghost()
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.quick_capture.show_meta_fields =
                                !view.quick_capture.show_meta_fields;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("qc-save-and-open")
                            .small()
                            .ghost()
                            .label("保存并打开")
                            .disabled(!has_notes_vault || submitting)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.submit_quick_capture(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("qc-save-inbox")
                            .small()
                            .primary()
                            .label("保存到收件箱")
                            .loading(submitting)
                            .disabled(!has_notes_vault || submitting)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.submit_quick_capture(false, window, cx);
                            })),
                    ),
            );

        col = col.child(action_bar);
        col.into_any_element()
    }

    fn render_quick_capture_recent_list(
        &self,
        has_notes_vault: bool,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut container = div()
            .id("quick-capture-recent-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(260.0))
            .max_h(px(420.0))
            .overflow_y_scroll()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(6.0));

        if !has_notes_vault {
            container = container.child(
                div()
                    .py(px(32.0))
                    .text_center()
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("请先打开「笔记域」笔记库以浏览收件箱。"),
            );
            return container.into_any_element();
        }

        if self.quick_capture.loading_inbox && self.quick_capture.inbox_notes.is_empty() {
            container = container.child(
                div()
                    .py(px(32.0))
                    .text_center()
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("正在读取离线闪念收件箱…"),
            );
            return container.into_any_element();
        }

        if self.quick_capture.inbox_notes.is_empty() {
            container = container.child(
                div()
                    .py(px(36.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(ui_rem(13.0))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "收件箱 `{}/` 还没有闪念记录。",
                                self.quick_capture.inbox_folder_resolved
                            )),
                    )
                    .child(
                        Button::new("qc-empty-new")
                            .small()
                            .primary()
                            .label("立即记一条")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.quick_capture.tab = QuickCaptureTab::Capture;
                                let focus = view.quick_capture.body_input.read(cx).focus_handle(cx);
                                window.focus(&focus, cx);
                                cx.notify();
                            })),
                    ),
            );
            return container.into_any_element();
        }

        for (idx, note) in self.quick_capture.inbox_notes.iter().enumerate() {
            let rel_path = note.relative_path.clone();
            let time_label = note
                .modified_unix_ms
                .map(format_relative_time_zh)
                .unwrap_or_default();

            let mut meta_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .flex_wrap();
            if !time_label.is_empty() {
                meta_row = meta_row.child(
                    div()
                        .text_size(ui_rem(11.0))
                        .text_color(p.text_secondary)
                        .child(time_label),
                );
            }
            if note.attachment_count > 0 {
                meta_row = meta_row.child(pill_badge(
                    format!("{} 个附件", note.attachment_count),
                    p.hover_bg,
                    p.text_secondary,
                ));
            }
            for tag in note.tags.iter().take(4) {
                meta_row = meta_row.child(pill_badge(format!("#{tag}"), p.accent_soft, p.accent));
            }

            container = container.child(
                div()
                    .id(("qc-recent-row", idx))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(radius::MD)
                    .border_1()
                    .border_color(p.border_subtle)
                    .bg(p.window_bg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover_bg))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.close_active_overlay(window, cx);
                        view.request_open_document_at_line(
                            rel_path.clone(),
                            None,
                            true,
                            window,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(note.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(format_file_size(note.size_bytes)),
                            ),
                    )
                    .when(!note.snippet.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_secondary)
                                .truncate()
                                .child(note.snippet.clone()),
                        )
                    })
                    .child(meta_row),
            );
        }

        container.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_quick_note_tag_input_splits_mixed_delimiters() {
        assert_eq!(
            parse_quick_note_tag_input("#想法, 阅读，架构、  #Rust  "),
            vec![
                "想法".to_string(),
                "阅读".to_string(),
                "架构".to_string(),
                "Rust".to_string()
            ]
        );
        assert!(parse_quick_note_tag_input("  , ， ").is_empty());
    }
}
