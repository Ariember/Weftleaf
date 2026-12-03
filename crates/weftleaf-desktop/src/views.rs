use std::time::Duration;

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use weftleaf_core::{
    CoreError, CreateDocumentRequest, DaemonStatus, DirectoryEntry, DirectoryEntryKind,
    DocumentExternalState, DocumentReadMode, DocumentWriteOptions, LineEnding, OperationId,
    RecoveryDraftRequest, SaveDocumentOutcome, SaveDocumentRequest, UserConfig, VaultSummary,
};

use crate::commands::{NewDocument, OpenVaultDialog, SaveDocument, ToggleSidebar};
use crate::editor_adapter::EditorAdapter;
use crate::service_client::{DaemonSnapshot, ServiceClientHandle};
use crate::theme::{ThemePreference, WeftleafPalette, apply_theme};
use crate::view_models::{EditorSession, ExternalChangeNotice, PendingNavigation, SaveState};

const RECOVERY_DEBOUNCE: Duration = Duration::from_millis(1500);
const EXTERNAL_CHECK_INTERVAL: Duration = Duration::from_secs(3);

pub struct WeftleafApp {
    service_client: ServiceClientHandle,
    user_config: UserConfig,
    config_warnings: Vec<String>,
    theme_pref: ThemePreference,
    palette: WeftleafPalette,
    sidebar_open: bool,

    // Vault & directory navigation state
    vault: Option<VaultSummary>,
    current_dir: String,
    entries: Vec<DirectoryEntry>,
    unresolved_recoveries: usize,
    nav_loading: bool,

    // Inline new-note prompt state
    new_note_open: bool,
    new_note_input: Entity<InputState>,

    // Active editing session
    editor: EditorAdapter,
    session: Option<EditorSession>,
    pending_navigation: Option<PendingNavigation>,

    // Feedback & daemon status
    banner_error: Option<CoreError>,
    info_notice: Option<String>,
    daemon_loading: bool,
    daemon_capabilities: Vec<String>,
    daemon_status: Option<DaemonStatus>,
    daemon_error: Option<CoreError>,

    // Async request sequence guards (drop stale responses)
    latest_status_seq: u64,
    latest_open_seq: u64,
    latest_list_seq: u64,

    // Owned async task handles (auto-cancelled on replacement/drop)
    _status_task: Option<Task<()>>,
    _startup_task: Option<Task<()>>,
    _vault_task: Option<Task<()>>,
    _list_task: Option<Task<()>>,
    _doc_task: Option<Task<()>>,
    _save_task: Option<Task<()>>,
    _recovery_task: Option<Task<()>>,
    _external_check_task: Option<Task<()>>,
    _external_poll_task: Option<Task<()>>,
    _picker_task: Option<Task<()>>,
    _config_save_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WeftleafApp {
    pub fn new(
        service_client: ServiceClientHandle,
        initial_vault: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme_pref = ThemePreference::System;
        let palette = apply_theme(theme_pref, window.appearance(), cx);

        let editor = EditorAdapter::new(
            "",
            "请从左侧选择一个 Markdown 笔记，或点击「新建笔记」开始编辑…",
            window,
            cx,
            |view, window, cx| {
                view.on_editor_text_changed(window, cx);
            },
        );

        let new_note_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入笔记名称，如 架构笔记.md"));

        let new_note_sub =
            cx.subscribe_in(&new_note_input, window, |view, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    view.submit_new_note(window, cx);
                }
            });

        let appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            view.palette = apply_theme(view.theme_pref, window.appearance(), cx);
            cx.notify();
        });

        let activation_sub = cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.check_active_document_external_state(window, cx);
            }
        });

        let bounds_sub = cx.observe_window_bounds(window, |view, window, cx| {
            let bounds = window.bounds();
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w > 300.0 && h > 200.0 {
                view.user_config.window_width = Some(w);
                view.user_config.window_height = Some(h);
                view.persist_user_config(cx);
            }
        });

        let mut app = Self {
            service_client,
            user_config: UserConfig::default(),
            config_warnings: Vec::new(),
            theme_pref,
            palette,
            sidebar_open: true,
            vault: None,
            current_dir: String::new(),
            entries: Vec::new(),
            unresolved_recoveries: 0,
            nav_loading: false,
            new_note_open: false,
            new_note_input,
            editor,
            session: None,
            pending_navigation: None,
            banner_error: None,
            info_notice: None,
            daemon_loading: true,
            daemon_capabilities: Vec::new(),
            daemon_status: None,
            daemon_error: None,
            latest_status_seq: 0,
            latest_open_seq: 0,
            latest_list_seq: 0,
            _status_task: None,
            _startup_task: None,
            _vault_task: None,
            _list_task: None,
            _doc_task: None,
            _save_task: None,
            _recovery_task: None,
            _external_check_task: None,
            _external_poll_task: None,
            _picker_task: None,
            _config_save_task: None,
            _subscriptions: vec![new_note_sub, appearance_sub, activation_sub, bounds_sub],
        };

        app.refresh_daemon_status(cx);
        app.bootstrap_config_and_vault(initial_vault, window, cx);
        app.start_gentle_external_watcher(window, cx);
        app
    }

    fn bootstrap_config_and_vault(
        &mut self,
        cli_vault: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let cfg_res = client.load_user_config().await;
            let _ = this.update_in(cx, |view, window, cx| {
                let mut vault_to_open = cli_vault;
                match cfg_res {
                    Ok(loaded) => {
                        view.theme_pref = ThemePreference::from_config_str(&loaded.config.theme);
                        view.palette = apply_theme(view.theme_pref, window.appearance(), cx);
                        view.sidebar_open = loaded.config.sidebar_open;
                        if !loaded.unknown_keys.is_empty() {
                            view.config_warnings = vec![format!(
                                "config.toml 包含未识别配置项（未生效）: {}",
                                loaded.unknown_keys.join(", ")
                            )];
                        }
                        if vault_to_open.is_none() {
                            vault_to_open = loaded.config.last_vault_path.clone();
                        }
                        view.user_config = loaded.config;
                    }
                    Err(err) => {
                        view.config_warnings
                            .push(format!("未能读取用户配置，已使用默认值: {err}"));
                    }
                }

                if let Some(path) = vault_to_open {
                    view.open_vault_path(path, window, cx);
                }
                cx.notify();
            });
        });
        self._startup_task = Some(task);
    }

    fn start_gentle_external_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(EXTERNAL_CHECK_INTERVAL)
                    .await;
                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        if window.is_window_active() && view.session.is_some() {
                            view.check_active_document_external_state(window, cx);
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });
        self._external_poll_task = Some(task);
    }

    fn persist_user_config(&mut self, cx: &mut Context<Self>) {
        let client = self.service_client.clone();
        let cfg = self.user_config.clone();
        let task = cx.spawn(async move |_, _| {
            let _ = client.save_user_config(cfg).await;
        });
        self._config_save_task = Some(task);
    }

    fn refresh_daemon_status(&mut self, cx: &mut Context<Self>) {
        self.latest_status_seq = self.latest_status_seq.saturating_add(1);
        let seq = self.latest_status_seq;
        self.daemon_loading = true;
        cx.notify();

        let rx = self.service_client.request_status(seq);
        let task = cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_status_seq {
                    return;
                }
                view.daemon_loading = false;
                match result {
                    Ok(DaemonSnapshot {
                        request_seq,
                        handshake,
                        status,
                        error,
                    }) if request_seq == view.latest_status_seq => {
                        view.daemon_capabilities =
                            handshake.map(|h| h.capabilities).unwrap_or_default();
                        view.daemon_status = status;
                        view.daemon_error = error;
                    }
                    Ok(_) => return,
                    Err(_) => {
                        view.daemon_status = None;
                        view.daemon_error = Some(CoreError::new(
                            weftleaf_core::ErrorCode::TransportDisconnected,
                            "background IPC channel closed before responding",
                        ));
                    }
                }
                cx.notify();
            });
        });
        self._status_task = Some(task);
    }

    fn prompt_open_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择本地 Markdown 笔记库目录".into()),
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |view, window, cx| {
                    view.request_open_vault(dir_str, window, cx);
                });
            }
        });
        self._picker_task = Some(task);
    }

    fn request_open_vault(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.as_ref().is_some_and(|s| s.dirty) {
            self.pending_navigation = Some(PendingNavigation::OpenVault(path));
            cx.notify();
            return;
        }
        self.open_vault_path(path, window, cx);
    }

    fn open_vault_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_loading = true;
        self.banner_error = None;
        self.pending_navigation = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_vault(path).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.nav_loading = false;
                match res {
                    Ok(vault) => {
                        let vault_id = vault.vault_id;
                        view.user_config.last_vault_path = Some(vault.root_path.clone());
                        view.persist_user_config(cx);
                        view.vault = Some(vault);
                        view.current_dir.clear();
                        view.session = None;
                        view.editor.load_document_text("", window, cx);
                        view.info_notice = None;
                        view.load_directory_listing(vault_id, String::new(), window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._vault_task = Some(task);
    }

    fn load_directory_listing(
        &mut self,
        vault_id: weftleaf_core::VaultId,
        relative_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.latest_list_seq = self.latest_list_seq.saturating_add(1);
        let seq = self.latest_list_seq;
        self.nav_loading = true;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let list_res = client.list_directory(vault_id, relative_dir.clone()).await;
            let rec_res = client.list_recoveries(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.latest_list_seq {
                    return;
                }
                view.nav_loading = false;
                if let Ok(recs) = rec_res {
                    view.unresolved_recoveries = recs.len();
                }
                match list_res {
                    Ok(listing) => {
                        view.current_dir = listing.relative_dir;
                        let auto_open = if view.session.is_none() && view.current_dir.is_empty() {
                            listing
                                .entries
                                .iter()
                                .find(|e| e.kind == DirectoryEntryKind::MarkdownFile)
                                .map(|e| e.relative_path.clone())
                        } else {
                            None
                        };
                        view.entries = listing.entries;
                        if let Some(first_md) = auto_open {
                            view.open_document_now(first_md, window, cx);
                        }
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._list_task = Some(task);
    }

    fn request_open_document(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = &self.session {
            if session.relative_path == relative_path {
                return;
            }
            if session.dirty {
                self.pending_navigation = Some(PendingNavigation::OpenDocument(relative_path));
                cx.notify();
                return;
            }
        }
        self.open_document_now(relative_path, window, cx);
    }

    fn open_document_now(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        let seq = self.latest_open_seq;
        self.pending_navigation = None;
        self.banner_error = None;
        self.info_notice = None;
        self._recovery_task = None;

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_document(vault_id, relative_path).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.latest_open_seq {
                    return;
                }
                match res {
                    Ok(doc) => {
                        let text = doc.content.clone();
                        view.session = Some(EditorSession::from_opened(doc));
                        view.editor.load_document_text(&text, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._doc_task = Some(task);
    }

    fn on_editor_text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_rev = self.editor.bump_revision();
        let is_composing = self.editor.is_composing(cx);

        if let Some(session) = self.session.as_mut() {
            session.buffer_revision = new_rev;
            session.dirty = true;
            if !matches!(
                session.save_state,
                SaveState::Conflict { .. } | SaveState::Saving
            ) {
                session.save_state = SaveState::Unsaved;
            }
            // Start a fresh operation_id for the next logical edit save.
            session.pending_operation_id = None;
        }

        // Spec sections 8.5 & 9.3: NEVER write half-composed IME text into recovery drafts.
        if !is_composing && self.user_config.recovery_drafts_enabled {
            self.schedule_recovery_draft(new_rev, window, cx);
        }
        cx.notify();
    }

    fn schedule_recovery_draft(
        &mut self,
        target_buffer_rev: weftleaf_core::BufferRevision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        if !session.dirty || session.is_readonly() {
            return;
        }
        let expected_source = session.source_id;
        let client = self.service_client.clone();

        // Replacing `_recovery_task` automatically cancels the previous debounce timer.
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RECOVERY_DEBOUNCE).await;

            let maybe_req = this
                .update(cx, |view, cx| {
                    if view.editor.is_composing(cx) {
                        return None;
                    }
                    let session = view.session.as_ref()?;
                    if !session.dirty
                        || session.source_id != expected_source
                        || session.buffer_revision != target_buffer_rev
                        || session.last_recovery_saved_rev == Some(target_buffer_rev)
                    {
                        return None;
                    }
                    Some(RecoveryDraftRequest {
                        vault_id: session.vault_id,
                        source_id: session.source_id,
                        relative_path: session.relative_path.clone(),
                        base_revision: session.base_revision.clone(),
                        buffer_revision: target_buffer_rev,
                        content: view.editor.current_text(cx),
                    })
                })
                .ok()
                .flatten();

            let Some(req) = maybe_req else {
                return;
            };

            if let Ok(summary) = client.save_recovery_draft(req).await {
                let _ = this.update(cx, |view, cx| {
                    if let Some(session) = view.session.as_mut()
                        && session.source_id == summary.source_id
                    {
                        session.last_recovery_saved_rev = Some(summary.buffer_revision);
                        session.pending_recovery = Some(summary);
                    }
                    cx.notify();
                });
            }
        });
        self._recovery_task = Some(task);
    }

    fn save_active_document(
        &mut self,
        then_continue_nav: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.is_composing(cx) {
            self.info_notice = Some("输入法正在组合中，请先提交候选词再保存".to_string());
            cx.notify();
            return;
        }

        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.is_readonly() {
            self.info_notice = Some(
                "当前文件处于只读保护模式；若为混合换行文件，请先在上方提示栏选择显式转换"
                    .to_string(),
            );
            cx.notify();
            return;
        }

        let op_id = session
            .pending_operation_id
            .unwrap_or_else(OperationId::new);
        session.pending_operation_id = Some(op_id);
        session.save_state = SaveState::Saving;

        let req = SaveDocumentRequest {
            vault_id: session.vault_id,
            source_id: session.source_id,
            expected_revision: session.base_revision.clone(),
            content: self.editor.current_text(cx),
            encoding: session.encoding,
            operation_id: op_id,
            options: DocumentWriteOptions {
                line_ending_override: session.explicit_eol_override,
            },
        };
        let target_source = session.source_id;
        let saved_buffer_rev = session.buffer_revision;
        let target_vault = session.vault_id;
        let client = self.service_client.clone();
        self.banner_error = None;
        self.info_notice = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let save_res = client.save_document(req).await;
            let rec_count = client
                .list_recoveries(target_vault)
                .await
                .map(|r| r.len())
                .ok();

            let _ = this.update_in(cx, |view, window, cx| {
                if let Some(count) = rec_count {
                    view.unresolved_recoveries = count;
                }
                let Some(session) = view.session.as_mut() else {
                    return;
                };
                if session.source_id != target_source {
                    // User switched documents before save completed; do not mutate new session.
                    return;
                }

                match save_res {
                    Ok(SaveDocumentOutcome::Saved { new_revision, .. }) => {
                        session.base_revision = new_revision;
                        if let Some(override_eol) = session.explicit_eol_override.take() {
                            session.encoding.line_ending = override_eol;
                            session.read_mode = DocumentReadMode::Editable;
                        }
                        session.pending_operation_id = None;
                        session.external_notice = None;
                        session.pending_recovery = None;
                        if session.buffer_revision == saved_buffer_rev {
                            session.dirty = false;
                            session.save_state = SaveState::Saved;
                        } else {
                            // User typed more characters while save was in flight.
                            session.dirty = true;
                            session.save_state = SaveState::Unsaved;
                        }

                        if then_continue_nav
                            && !session.dirty
                            && let Some(nav) = view.pending_navigation.take()
                        {
                            view.execute_pending_navigation(nav, window, cx);
                        }
                    }
                    Ok(SaveDocumentOutcome::Conflict {
                        expected_revision,
                        observed_revision,
                        recovery_ref,
                        reason,
                        ..
                    }) => {
                        session.dirty = true;
                        session.pending_operation_id = None;
                        session.save_state = SaveState::Conflict {
                            expected_revision,
                            observed_revision,
                            recovery_ref,
                            reason,
                        };
                    }
                    Ok(SaveDocumentOutcome::CommittedWithConflict {
                        new_revision,
                        conflicting_backup_ref,
                        ..
                    }) => {
                        session.base_revision = new_revision;
                        session.pending_operation_id = None;
                        session.dirty = session.buffer_revision != saved_buffer_rev;
                        session.save_state = SaveState::CommittedWithConflict {
                            conflicting_backup_ref,
                        };
                    }
                    Err(err) => {
                        session.dirty = true;
                        session.save_state = SaveState::Error {
                            code: err.code,
                            message: err.message.clone(),
                            operation_id: err.operation_id,
                        };
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._save_task = Some(task);
    }

    fn save_conflict_as_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let vault_id = session.vault_id;
        let orig = session.relative_path.clone();
        let copy_path = build_conflict_copy_path(&orig);
        let content = self.editor.current_text(cx);
        let client = self.service_client.clone();
        let current_dir = self.current_dir.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path: copy_path.clone(),
                    content,
                    operation_id: OperationId::new(),
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(doc) => {
                        let text = doc.content.clone();
                        view.info_notice =
                            Some(format!("已另存为独立副本：`{}`", doc.relative_path));
                        view.session = Some(EditorSession::from_opened(doc));
                        view.editor.load_document_text(&text, window, cx);
                        view.load_directory_listing(vault_id, current_dir, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._save_task = Some(task);
    }

    fn reload_active_document_discarding_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rel_path) = self.session.as_ref().map(|s| s.relative_path.clone()) else {
            return;
        };
        self.open_document_now(rel_path, window, cx);
    }

    fn check_active_document_external_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        if matches!(session.save_state, SaveState::Saving) {
            return;
        }
        let vault_id = session.vault_id;
        let source_id = session.source_id;
        let rel_path = session.relative_path.clone();
        let known_rev = session.base_revision.clone();
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(ext_state) = client
                .check_document_state(vault_id, source_id, known_rev.clone())
                .await
            else {
                return;
            };

            match ext_state {
                DocumentExternalState::Unchanged { .. } => {}
                DocumentExternalState::ModifiedExternally { observed_revision, .. } => {
                    let is_dirty = this
                        .update(cx, |view, _| {
                            view.session
                                .as_ref()
                                .filter(|s| s.source_id == source_id && s.base_revision == known_rev)
                                .map(|s| s.dirty)
                        })
                        .ok()
                        .flatten();

                    match is_dirty {
                        Some(false) => {
                            // Clean buffer: silently reload new version while preserving cursor position (spec section 8.4).
                            if let Ok(reloaded) = client.open_document(vault_id, rel_path).await {
                                let _ = this.update_in(cx, |view, window, cx| {
                                    if let Some(current) = &view.session
                                        && current.source_id == source_id
                                        && !current.dirty
                                    {
                                        let text = reloaded.content.clone();
                                        view.session = Some(EditorSession::from_opened(reloaded));
                                        view.editor.reload_preserving_cursor(&text, window, cx);
                                        view.info_notice = Some(
                                            "检测到外部修改（当前无未保存改动），已自动重新载入最新版本"
                                                .to_string(),
                                        );
                                        cx.notify();
                                    }
                                });
                            }
                        }
                        Some(true) => {
                            // Dirty buffer: NEVER overwrite! Mark external change notice.
                            let _ = this.update(cx, |view, cx| {
                                if let Some(session) = view.session.as_mut()
                                    && session.source_id == source_id
                                {
                                    session.external_notice = Some(
                                        ExternalChangeNotice::ModifiedExternally {
                                            observed_revision,
                                        },
                                    );
                                    cx.notify();
                                }
                            });
                        }
                        None => {}
                    }
                }
                DocumentExternalState::DeletedExternally => {
                    let _ = this.update_in(cx, |view, window, cx| {
                        if let Some(session) = view.session.as_mut()
                            && session.source_id == source_id
                        {
                            session.external_notice = Some(ExternalChangeNotice::DeletedExternally);
                            let rev = session.buffer_revision;
                            if session.dirty && view.user_config.recovery_drafts_enabled {
                                view.schedule_recovery_draft(rev, window, cx);
                            }
                            cx.notify();
                        }
                    });
                }
            }
        });
        self._external_check_task = Some(task);
    }

    fn toggle_new_note_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault.is_none() {
            self.info_notice = Some("请先打开一个本地 Markdown 目录，再新建笔记".to_string());
            cx.notify();
            return;
        }
        self.new_note_open = !self.new_note_open;
        if self.new_note_open {
            self.new_note_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn submit_new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let raw_name = self.new_note_input.read(cx).value().trim().to_string();
        if raw_name.is_empty() {
            return;
        }
        let with_ext = if raw_name.to_ascii_lowercase().ends_with(".md")
            || raw_name.to_ascii_lowercase().ends_with(".markdown")
        {
            raw_name
        } else {
            format!("{raw_name}.md")
        };

        let relative_path = if self.current_dir.is_empty() {
            with_ext
        } else {
            format!("{}/{with_ext}", self.current_dir)
        };

        let stem = relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&relative_path)
            .trim_end_matches(".md")
            .trim_end_matches(".markdown");
        let initial_content = format!("# {stem}\n\n");

        let client = self.service_client.clone();
        let current_dir = self.current_dir.clone();
        self.new_note_open = false;
        self.banner_error = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path,
                    content: initial_content,
                    operation_id: OperationId::new(),
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(doc) => {
                        let text = doc.content.clone();
                        view.session = Some(EditorSession::from_opened(doc));
                        view.editor.load_document_text(&text, window, cx);
                        view.load_directory_listing(vault_id, current_dir, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._doc_task = Some(task);
    }

    fn execute_pending_navigation(
        &mut self,
        nav: PendingNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match nav {
            PendingNavigation::OpenDocument(rel) => self.open_document_now(rel, window, cx),
            PendingNavigation::OpenVault(path) => self.open_vault_path(path, window, cx),
        }
    }

    fn enable_explicit_eol_conversion(&mut self, target: LineEnding, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_mut() {
            session.explicit_eol_override = Some(target);
            session.dirty = true;
            session.save_state = SaveState::Unsaved;
            self.info_notice = Some(format!(
                "已解锁编辑：下次保存时将显式转换为 {} 换行符",
                target.label()
            ));
            cx.notify();
        }
    }

    fn navigate_up_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let parent = match self.current_dir.rsplit_once('/') {
            Some((prefix, _)) => prefix.to_string(),
            None => String::new(),
        };
        self.load_directory_listing(vault_id, parent, window, cx);
    }

    fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_pref = self.theme_pref.cycle();
        self.palette = apply_theme(self.theme_pref, window.appearance(), cx);
        self.user_config.theme = self.theme_pref.as_config_str().to_string();
        self.persist_user_config(cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.user_config.sidebar_open = self.sidebar_open;
        self.persist_user_config(cx);
        cx.notify();
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let theme_label = format!("主题: {}", self.theme_pref.label());
        let can_save = self
            .session
            .as_ref()
            .is_some_and(|s| !s.is_readonly() && !matches!(s.save_state, SaveState::Saving));
        let save_badge = self.session.as_ref().map(|s| &s.save_state);

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(44.0))
            .px(px(14.0))
            .bg(p.window_bg)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("toggle-sidebar")
                            .ghost()
                            .compact()
                            .label(if self.sidebar_open {
                                "隐藏侧栏"
                            } else {
                                "显示侧栏"
                            })
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_sidebar(cx))),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Weftleaf · 笺织"),
                    )
                    .child(
                        Button::new("open-vault")
                            .outline()
                            .compact()
                            .label("打开目录")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.prompt_open_vault(window, cx);
                            })),
                    )
                    .child(
                        Button::new("new-note")
                            .outline()
                            .compact()
                            .label("新建笔记")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.toggle_new_note_panel(window, cx);
                            })),
                    )
                    .child(
                        Button::new("save-note")
                            .primary()
                            .compact()
                            .label("保存 (Ctrl+S)")
                            .disabled(!can_save)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.save_active_document(false, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(save_badge, |el, state| {
                        let (bg, fg) = match state {
                            SaveState::Saved => (p.accent_soft, p.status_ok),
                            SaveState::Unsaved | SaveState::Saving => {
                                (p.status_warn_bg, p.status_warn)
                            }
                            SaveState::Conflict { .. }
                            | SaveState::CommittedWithConflict { .. }
                            | SaveState::Error { .. } => (p.status_err_bg, p.status_err),
                        };
                        el.child(
                            div()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(bg)
                                .text_color(fg)
                                .text_size(px(12.0))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(state.badge_label()),
                        )
                    })
                    .child(
                        Button::new("cycle-theme")
                            .outline()
                            .compact()
                            .label(theme_label)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.cycle_theme(window, cx);
                            })),
                    ),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let active_path = self.session.as_ref().map(|s| s.relative_path.as_str());

        let header = if let Some(vault) = &self.vault {
            let vault_id = vault.vault_id;
            let cur_dir = self.current_dir.clone();
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(vault.display_name.clone()),
                        )
                        .child(
                            Button::new("refresh-dir")
                                .ghost()
                                .compact()
                                .label("刷新")
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.load_directory_listing(
                                        vault_id,
                                        cur_dir.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                )
                .when(!self.current_dir.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!("/{}", self.current_dir))
                            .child(
                                Button::new("dir-up")
                                    .ghost()
                                    .compact()
                                    .label("上级")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.navigate_up_dir(window, cx);
                                    })),
                            ),
                    )
                })
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .child("尚未打开本地笔记库目录"),
                )
                .child(
                    Button::new("sidebar-open-vault")
                        .primary()
                        .compact()
                        .label("选择笔记目录…")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.prompt_open_vault(window, cx);
                        })),
                )
        };

        let mut file_list = div()
            .id("vault-file-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(2.0))
            .overflow_y_scroll();

        if self.nav_loading {
            file_list = file_list.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child("正在读取目录…"),
            );
        } else if self.vault.is_some() && self.entries.is_empty() {
            file_list = file_list.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child("当前目录暂无文件，可点击「新建笔记」"),
            );
        } else {
            for (idx, entry) in self.entries.iter().enumerate() {
                let is_selected = active_path == Some(entry.relative_path.as_str());
                let rel = entry.relative_path.clone();
                let kind = entry.kind;
                let vault_id_opt = self.vault.as_ref().map(|v| v.vault_id);

                let prefix = match kind {
                    DirectoryEntryKind::Directory => "▸ ",
                    DirectoryEntryKind::MarkdownFile => "• ",
                    DirectoryEntryKind::OtherFile => "  ",
                };
                let label = format!("{prefix}{}", entry.name);
                let text_color = match kind {
                    DirectoryEntryKind::OtherFile => p.text_secondary,
                    _ => p.text_primary,
                };

                file_list = file_list.child(
                    div()
                        .id(("file-entry", idx))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .text_size(px(13.0))
                        .text_color(text_color)
                        .when(is_selected, |el| {
                            el.bg(p.selected_bg)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                        })
                        .hover(move |s| {
                            s.bg(if is_selected {
                                p.selected_bg
                            } else {
                                p.hover_bg
                            })
                        })
                        .on_click(cx.listener(move |view, _, window, cx| match kind {
                            DirectoryEntryKind::Directory => {
                                if let Some(vid) = vault_id_opt {
                                    view.load_directory_listing(vid, rel.clone(), window, cx);
                                }
                            }
                            DirectoryEntryKind::MarkdownFile | DirectoryEntryKind::OtherFile => {
                                view.request_open_document(rel.clone(), window, cx);
                            }
                        }))
                        .child(label),
                );
            }
        }

        let daemon_footer = if let Some(status) = &self.daemon_status {
            format!(
                "weftleafd PID {} · {} 客户端",
                status.pid, status.active_clients
            )
        } else if let Some(err) = &self.daemon_error {
            format!("后台断开: {}", err.code)
        } else {
            "后台连接中…".to_string()
        };

        div()
            .flex()
            .flex_col()
            .w(px(268.0))
            .h_full()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .p(px(12.0))
            .gap(px(10.0))
            .child(header)
            .when(self.new_note_open, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .bg(p.panel_bg)
                        .border_1()
                        .border_color(p.border)
                        .child(Input::new(&self.new_note_input))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::new("confirm-new-note")
                                        .primary()
                                        .compact()
                                        .label("创建")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.submit_new_note(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("cancel-new-note")
                                        .ghost()
                                        .compact()
                                        .label("取消")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.new_note_open = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .child(file_list)
            .child(
                div()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .when(self.unresolved_recoveries > 0, |el| {
                        el.child(div().text_size(px(11.0)).text_color(p.status_warn).child(
                            format!(
                                "未解决恢复项: {}（保存在 .weftleaf/recovery）",
                                self.unresolved_recoveries
                            ),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(daemon_footer)
                            .child(
                                Button::new("sidebar-refresh-daemon")
                                    .ghost()
                                    .compact()
                                    .label(if self.daemon_loading { "…" } else { "重连" })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_daemon_status(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "Profile: {}",
                                self.service_client.profile_display()
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_secondary)
                            .child(format!("Pipe: {}", self.service_client.pipe_name())),
                    )
                    .when(!self.daemon_capabilities.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(p.text_secondary)
                                .child(format!("能力: {}", self.daemon_capabilities.join(", "))),
                        )
                    }),
            )
    }

    fn render_banners(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let mut stack = div().flex().flex_col().gap(px(6.0));

        if let Some(pending) = self.pending_navigation.clone() {
            let target_label = match &pending {
                PendingNavigation::OpenDocument(path) => format!("切换到 `{path}`"),
                PendingNavigation::OpenVault(path) => format!("打开目录 `{path}`"),
            };
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(p.status_warn_bg)
                    .border_1()
                    .border_color(p.status_warn)
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_primary)
                            .child(format!("当前笔记有未保存修改，准备{target_label}：")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                Button::new("nav-save-continue")
                                    .primary()
                                    .compact()
                                    .label("保存并继续")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save_active_document(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("nav-discard-continue")
                                    .outline()
                                    .compact()
                                    .label("放弃修改")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.pending_navigation = None;
                                        view.execute_pending_navigation(
                                            pending.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("nav-cancel")
                                    .ghost()
                                    .compact()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.pending_navigation = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        if let Some(session) = &self.session {
            match &session.save_state {
                SaveState::Conflict {
                    recovery_ref,
                    reason,
                    ..
                } => {
                    stack = stack.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .bg(p.status_err_bg)
                            .border_1()
                            .border_color(p.status_err)
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(p.status_err)
                                    .child(format!("保存冲突：{reason}")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_primary)
                                    .child(format!("已自动保留恢复副本：{recovery_ref}")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(
                                        Button::new("conflict-save-copy")
                                            .primary()
                                            .compact()
                                            .label("另存为副本")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.save_conflict_as_copy(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("conflict-reload")
                                            .outline()
                                            .compact()
                                            .label("放弃修改并重新载入磁盘版本")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.reload_active_document_discarding_changes(
                                                    window, cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
                SaveState::CommittedWithConflict {
                    conflicting_backup_ref,
                } => {
                    stack = stack.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .bg(p.status_warn_bg)
                            .border_1()
                            .border_color(p.status_warn)
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(p.status_warn)
                                    .child("提交窗口检测到外部并发修改（已保存当前版本，同时保留外部冲突备份）"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_primary)
                                    .child(format!("外部版本备份路径：{conflicting_backup_ref}")),
                            ),
                    );
                }
                _ => {}
            }

            if let Some(ext) = &session.external_notice {
                let msg = match ext {
                    ExternalChangeNotice::ModifiedExternally { .. } => {
                        "检测到文件已在外部被修改；当前未保存内容已保留，不会被覆盖"
                    }
                    ExternalChangeNotice::DeletedExternally => {
                        "检测到磁盘上的原文件已被外部删除；当前内容与恢复草稿已保留"
                    }
                };
                stack = stack.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn)
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .child(msg),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::new("ext-save-copy")
                                        .outline()
                                        .compact()
                                        .label("另存副本")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.save_conflict_as_copy(window, cx);
                                        })),
                                )
                                .when(
                                    matches!(ext, ExternalChangeNotice::ModifiedExternally { .. }),
                                    |el| {
                                        el.child(
                                            Button::new("ext-reload")
                                                .outline()
                                                .compact()
                                                .label("重新载入（放弃修改）")
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.reload_active_document_discarding_changes(
                                                        window, cx,
                                                    );
                                                })),
                                        )
                                    },
                                ),
                        ),
                );
            }

            if let DocumentReadMode::ReadOnlyMixedLineEndings { reason } = &session.read_mode
                && session.explicit_eol_override.is_none()
            {
                stack = stack.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn)
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .child(reason.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::new("eol-to-lf")
                                        .outline()
                                        .compact()
                                        .label("转为 LF 并编辑")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.enable_explicit_eol_conversion(LineEnding::Lf, cx);
                                        })),
                                )
                                .child(
                                    Button::new("eol-to-crlf")
                                        .outline()
                                        .compact()
                                        .label("转为 CRLF 并编辑")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.enable_explicit_eol_conversion(
                                                LineEnding::Crlf,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                );
            }

            if let Some(notice) = &session.degraded_notice {
                stack = stack.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(p.status_warn_bg)
                        .text_size(px(12.0))
                        .text_color(p.status_warn)
                        .child(notice.clone()),
                );
            }

            if let Some(rec) = &session.pending_recovery {
                stack = stack.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn)
                        .text_size(px(11.0))
                        .text_color(p.text_primary)
                        .child(format!(
                            "存在恢复记录 ({:?} · buf rev {}): {}",
                            rec.kind, rec.buffer_revision, rec.recovery_path
                        )),
                );
            }
        }

        if let Some(err) = &self.banner_error {
            let op_suffix = err
                .operation_id
                .map(|id| format!(" · op={id}"))
                .unwrap_or_default();
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(p.status_err_bg)
                    .border_1()
                    .border_color(p.status_err)
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.status_err)
                            .child(format!("[{}] {}{op_suffix}", err.code, err.message)),
                    )
                    .child(
                        Button::new("dismiss-err")
                            .ghost()
                            .compact()
                            .label("关闭")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.banner_error = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        if let Some(info) = &self.info_notice {
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.accent_soft)
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.accent)
                            .child(info.clone()),
                    )
                    .child(
                        Button::new("dismiss-info")
                            .ghost()
                            .compact()
                            .label("知道了")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.info_notice = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        for warning in &self.config_warnings {
            stack = stack.child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.status_warn_bg)
                    .text_size(px(11.0))
                    .text_color(p.status_warn)
                    .child(warning.clone()),
            );
        }

        stack
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let metrics = self.editor.metrics(cx);

        let daemon_summary = if let Some(status) = &self.daemon_status {
            format!(
                "weftleafd PID {} · {} 客户端 · 索引 {}",
                status.pid, status.active_clients, status.index_state
            )
        } else if let Some(err) = &self.daemon_error {
            format!("后台断开: {}", err.code)
        } else {
            "后台连接中…".to_string()
        };

        let dot_color = if self.daemon_status.is_some() {
            p.status_ok
        } else if self.daemon_error.is_some() {
            p.status_err
        } else {
            p.status_warn
        };

        let encoding_text: SharedString = self
            .session
            .as_ref()
            .map(|s| s.encoding_badge().into())
            .unwrap_or_else(|| "UTF-8".into());

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(28.0))
            .px(px(12.0))
            .bg(p.window_bg)
            .border_t_1()
            .border_color(p.border)
            .text_size(px(12.0))
            .text_color(p.text_secondary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().size(px(7.0)).rounded_full().bg(dot_color))
                    .child(daemon_summary),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.0))
                    .when(metrics.is_composing, |el| {
                        el.child(
                            div()
                                .text_color(p.accent)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child("IME 组合中"),
                        )
                    })
                    .when_some(self.session.as_ref(), |el, s| el.child(s.short_revision()))
                    .child(format!("行 {}, 列 {}", metrics.line, metrics.column))
                    .child(format!(
                        "{} 行 · {} 字符",
                        metrics.line_count, metrics.char_count
                    ))
                    .child(encoding_text),
            )
    }
}

fn build_conflict_copy_path(original: &str) -> String {
    let short = &uuid::Uuid::new_v4().to_string()[..6];
    if let Some(stem) = original.strip_suffix(".md") {
        format!("{stem}.conflict-{short}.md")
    } else if let Some(stem) = original.strip_suffix(".markdown") {
        format!("{stem}.conflict-{short}.markdown")
    } else {
        format!("{original}.conflict-{short}.md")
    }
}

impl Drop for WeftleafApp {
    fn drop(&mut self) {
        self.service_client.shutdown();
    }
}

impl Render for WeftleafApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let readonly = self.session.as_ref().is_none_or(EditorSession::is_readonly);

        div()
            .id("weftleaf-root")
            .flex()
            .flex_col()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text_primary)
            .on_action(cx.listener(|view, _: &SaveDocument, window, cx| {
                view.save_active_document(false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &NewDocument, window, cx| {
                view.toggle_new_note_panel(window, cx);
            }))
            .on_action(cx.listener(|view, _: &OpenVaultDialog, window, cx| {
                view.prompt_open_vault(window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleSidebar, _, cx| {
                view.toggle_sidebar(cx);
            }))
            .child(self.render_top_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.sidebar_open, |el| el.child(self.render_sidebar(cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(p.panel_bg)
                            .px(px(20.0))
                            .py(px(12.0))
                            .gap(px(10.0))
                            .child(self.render_banners(cx))
                            .when_some(self.session.as_ref(), |el, session| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .pb(px(8.0))
                                        .border_b_1()
                                        .border_color(p.border)
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(p.text_primary)
                                                .child(format!(
                                                    "{}{}",
                                                    session.relative_path,
                                                    if session.dirty { " *" } else { "" }
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(p.text_secondary)
                                                .child(format!(
                                                    "{} · {}",
                                                    session.short_revision(),
                                                    session.encoding_badge()
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .w_full()
                                        .child(self.editor.render_editor(&p, readonly)),
                                )
                            })
                            .when(self.session.is_none(), |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .text_size(px(16.0))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child("Weftleaf · 笺织"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .text_color(p.text_secondary)
                                                .child("打开一个本地 Markdown 目录，或点击「新建笔记」开始记录。"),
                                        )
                                        .child(
                                            Button::new("empty-open-vault")
                                                .primary()
                                                .label("打开本地 Markdown 目录")
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.prompt_open_vault(window, cx);
                                                })),
                                        ),
                                )
                            }),
                    ),
            )
            .child(self.render_status_bar(cx))
    }
}
