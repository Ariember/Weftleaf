//! Settings → **云同步** panel: pairing, live status, Conflict Recovery Center, and Attachment
//! & Local Cache Space Governance (Stage 2, CLOUD_SYNC_SPEC §05, §07.1, §07.3, §08).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Div, ElementId, Entity, FontWeight, Hsla,
    IntoElement, ParentElement as _, SharedString, Styled as _, Window, div, px,
};
use weftleaf_core::{
    AttachmentGovernanceEntry, AttachmentGovernanceFilter, AttachmentGovernanceReport,
    DeleteDocumentRequest, OperationId, RecoveryDraftSummary, RecoveryKind, SyncBindingStatus,
    SyncPairingRequest, SyncSetEnabledRequest, SyncStateKind, SyncUnbindRequest, VaultKind,
    WEBDAV_SYNC_INTERVAL_SECS_DEFAULT, WebDavCredentialScope, WebDavSyncConfigureRequest,
    WebDavSyncSetEnabledRequest, WebDavSyncStatus, WebDavSyncUnbindRequest,
    WebDavTestConnectionRequest, filter_attachment_governance_entries, format_file_size,
    is_canvas_path, is_markdown_path,
};

use crate::ai_bindings_ui::format_relative_time_zh;
use crate::icons::{
    WeftleafIcon, icon_size, labeled_icon_button, sized_icon, status_bar_icon_button,
};
use crate::settings_panel::{pill_badge, settings_section_card, status_pill};
use crate::theme::{WeftleafPalette, radius, resolve_mono_font, ui_rem};
use crate::ui::Segmented;
use crate::view_models::{ActiveOverlay, FilePreviewSession, SettingsSection};
use crate::views::WeftleafApp;

pub type AttachmentFilter = AttachmentGovernanceFilter;

/// UI state owned by [`WeftleafApp`] for Settings → 云同步 and the status bar indicator.
pub struct CloudSyncUiState {
    pub status: Option<SyncBindingStatus>,
    pub webdav_status: Option<WebDavSyncStatus>,
    /// Unbound provider selector: `false` = Self-hosted server, `true` = WebDAV bi-directional sync.
    pub use_webdav_tab: bool,
    change_watch: Option<gpui_kit::Task<()>>,
    pub recoveries: Vec<RecoveryDraftSummary>,
    pub governance: Option<AttachmentGovernanceReport>,
    pub attachment_filter: AttachmentFilter,
    pub server_url_input: Entity<InputState>,
    pub pairing_code_input: Entity<InputState>,
    /// Multi-line field for `weftleaf-server pair` JSON, so it stays readable.
    pub pairing_json_input: Entity<TextareaState>,
    /// Pairing form mode: `true` = paste JSON, `false` = one-time code + server URL.
    pub pair_with_json: bool,
    pub device_name_input: Entity<InputState>,
    // WebDAV bi-directional sync inputs
    pub webdav_url_input: Entity<InputState>,
    pub webdav_username_input: Entity<InputState>,
    pub webdav_password_input: Entity<InputState>,
    pub webdav_remote_path_input: Entity<InputState>,
    pub webdav_interval_input: Entity<InputState>,
    pub confirm_unbind: bool,
    pub confirm_unbind_webdav: bool,
    pub revoke_remote_on_unbind: bool,
    pub loading: bool,
    pub governance_loading: bool,
    pub busy: bool,
    pub error_message: Option<String>,
    pub notice_message: Option<String>,
}

impl CloudSyncUiState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let server_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("服务端地址，例如 https://sync.example.com")
        });
        let pairing_code_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("粘贴一次性配对码"));
        let pairing_json_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(6, 14)
                .placeholder("粘贴 `weftleaf-server pair` 输出的 JSON")
        });
        let device_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选设备名称（留空则自动使用本机主机名）")
        });
        let webdav_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("例如 https://dav.jianguoyun.com/dav 或 Nextcloud WebDAV 地址")
        });
        let webdav_username_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("WebDAV 账号（邮箱或用户名）"));
        let webdav_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("应用密码（更新配置时留空则保留现有密码）")
        });
        let webdav_remote_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("Weftleaf/Notes")
                .placeholder("远端目录，例如 Weftleaf/Notes（首次同步自动创建）")
        });
        let webdav_interval_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(WEBDAV_SYNC_INTERVAL_SECS_DEFAULT.to_string())
                .placeholder("轮询间隔秒数（范围 30–86400，默认 300）")
        });
        Self {
            status: None,
            webdav_status: None,
            use_webdav_tab: false,
            change_watch: None,
            recoveries: Vec::new(),
            governance: None,
            attachment_filter: AttachmentFilter::All,
            server_url_input,
            pairing_code_input,
            pairing_json_input,
            pair_with_json: true,
            device_name_input,
            webdav_url_input,
            webdav_username_input,
            webdav_password_input,
            webdav_remote_path_input,
            webdav_interval_input,
            confirm_unbind: false,
            confirm_unbind_webdav: false,
            revoke_remote_on_unbind: true,
            loading: false,
            governance_loading: false,
            busy: false,
            error_message: None,
            notice_message: None,
        }
    }

    pub fn clear_for_vault_switch(&mut self) {
        self.change_watch = None;
        self.status = None;
        self.webdav_status = None;
        self.recoveries.clear();
        self.governance = None;
        self.confirm_unbind = false;
        self.confirm_unbind_webdav = false;
        self.error_message = None;
        self.notice_message = None;
    }
}

pub fn filter_governance_entries(
    entries: &[AttachmentGovernanceEntry],
    filter: AttachmentFilter,
) -> Vec<&AttachmentGovernanceEntry> {
    filter_attachment_governance_entries(entries, filter)
}

pub(crate) fn sync_cursor_advanced(
    prev: Option<&SyncBindingStatus>,
    next: &SyncBindingStatus,
) -> bool {
    prev.is_some_and(|old| {
        old.bound
            && next.bound
            && (old.applied_cursor != next.applied_cursor || old.vault_epoch != next.vault_epoch)
    })
}

impl WeftleafApp {
    fn watch_synced_content(
        &mut self,
        vault_id: weftleaf_core::VaultId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sync_ui.change_watch.is_some()
            || !self
                .daemon_capabilities
                .iter()
                .any(|cap| cap == weftleaf_protocol::CAPABILITY_SYNC_WATCH)
        {
            return;
        }
        let client = self.service_client.clone();
        self.sync_ui.change_watch = Some(cx.spawn_in(window, async move |this, cx| {
            let mut changes = client.subscribe_sync_changes(vault_id).await;
            while changes.recv().await.is_some() {
                if !this
                    .update_in(cx, |view, window, cx| {
                        if view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id) {
                            return false;
                        }
                        view.refresh_synced_content(window, cx);
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
            let _ = this.update(cx, |view, _| view.sync_ui.change_watch = None);
        }));
    }

    pub(crate) fn refresh_synced_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_file_tree(window, cx);
        self.check_active_document_external_state_with_rename_check(window, cx, true);
        self.check_active_canvas_external_state(window, cx);
    }

    /// Opens Settings directly to the **云同步** section and loads live status, conflicts, and
    /// attachment space governance data from `weftleafd`.
    pub(crate) fn open_settings_cloud_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.settings_section = SettingsSection::CloudSync;
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.sync_ui.confirm_unbind = false;
        self.refresh_cloud_sync_panel(cx);
        let _ = window;
        cx.notify();
    }

    /// Lightweight background poll for status bar indicator & conflict count.
    pub(crate) fn refresh_sync_status_lightweight(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        if vault.kind != VaultKind::Notes {
            self.sync_ui.status = None;
            self.sync_ui.webdav_status = None;
            return;
        }
        let vault_id = vault.vault_id;
        let client = self.service_client.clone();
        let task = cx.spawn(async move |this, cx| {
            let status_res = client.get_sync_status(vault_id).await;
            let webdav_res = client.get_webdav_sync_status(vault_id).await;
            let _ = this.update(cx, |view, cx| {
                if view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id) {
                    return;
                }
                if let Ok(st) = status_res {
                    view.unresolved_recoveries = st.unresolved_recovery_count;
                    view.sync_ui.status = Some(st);
                }
                if let Ok(wst) = webdav_res {
                    view.unresolved_recoveries = view
                        .unresolved_recoveries
                        .max(wst.unresolved_recovery_count);
                    view.sync_ui.webdav_status = Some(wst);
                }
                cx.notify();
            });
        });
        self._sync_status_task = Some(task);
    }

    /// Window-aware lightweight sync poll: whenever the daemon's `applied_cursor` or `vault_epoch`
    /// advances, refreshes the file tree and reloads the active document/canvas (including remote
    /// renames) so side-by-side or background windows update automatically.
    pub(crate) fn refresh_sync_status_lightweight_in_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        if vault.kind != VaultKind::Notes {
            self.sync_ui.status = None;
            self.sync_ui.webdav_status = None;
            return;
        }
        let vault_id = vault.vault_id;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let status_res = client.get_sync_status(vault_id).await;
            let webdav_res = client.get_webdav_sync_status(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id) {
                    return;
                }
                let mut should_watch = false;
                let mut advanced = false;
                if let Ok(st) = status_res {
                    advanced = sync_cursor_advanced(view.sync_ui.status.as_ref(), &st);
                    if st.bound && st.sync_enabled {
                        should_watch = true;
                    }
                    view.unresolved_recoveries = st.unresolved_recovery_count;
                    view.sync_ui.status = Some(st);
                }
                if let Ok(wst) = webdav_res {
                    if wst.bound && wst.enabled {
                        should_watch = true;
                    }
                    view.unresolved_recoveries = view
                        .unresolved_recoveries
                        .max(wst.unresolved_recovery_count);
                    view.sync_ui.webdav_status = Some(wst);
                }
                if should_watch {
                    view.watch_synced_content(vault_id, window, cx);
                } else {
                    view.sync_ui.change_watch = None;
                }
                if advanced {
                    view.refresh_synced_content(window, cx);
                }
                cx.notify();
            });
        });
        self._sync_status_task = Some(task);
    }

    /// Loads full Cloud Sync & WebDAV status, unresolved recoveries, and attachment governance report.
    pub(crate) fn refresh_cloud_sync_panel(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault.as_ref() else {
            self.sync_ui.clear_for_vault_switch();
            return;
        };
        let vault_id = vault.vault_id;
        let is_notes = vault.kind == VaultKind::Notes;
        self.latest_sync_seq = self.latest_sync_seq.saturating_add(1);
        let seq = self.latest_sync_seq;
        self.sync_ui.loading = true;
        self.sync_ui.governance_loading = is_notes;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let status_res = if is_notes {
                Some(client.get_sync_status(vault_id).await)
            } else {
                None
            };
            let webdav_res = if is_notes {
                Some(client.get_webdav_sync_status(vault_id).await)
            } else {
                None
            };
            let recoveries_res = client.list_recoveries(vault_id).await;
            let gov_res = if is_notes {
                Some(client.inspect_attachment_governance(vault_id).await)
            } else {
                None
            };

            let _ = this.update(cx, |view, cx| {
                if view.latest_sync_seq != seq
                    || view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id)
                {
                    return;
                }
                view.sync_ui.loading = false;
                view.sync_ui.governance_loading = false;

                if let Some(res) = status_res {
                    match res {
                        Ok(st) => {
                            view.unresolved_recoveries = st.unresolved_recovery_count;
                            view.sync_ui.status = Some(st);
                        }
                        Err(err) => {
                            view.sync_ui.error_message = Some(format!("加载云同步状态失败：{err}"));
                        }
                    }
                } else {
                    view.sync_ui.status = None;
                }

                if let Some(Ok(wst)) = webdav_res {
                    if wst.bound {
                        view.sync_ui.use_webdav_tab = true;
                    }
                    view.unresolved_recoveries = view
                        .unresolved_recoveries
                        .max(wst.unresolved_recovery_count);
                    view.sync_ui.webdav_status = Some(wst);
                } else if !is_notes {
                    view.sync_ui.webdav_status = None;
                }

                if let Ok(recs) = recoveries_res {
                    view.unresolved_recoveries = recs.len();
                    view.sync_ui.recoveries = recs;
                }

                if let Some(res) = gov_res {
                    match res {
                        Ok(gov) => view.sync_ui.governance = Some(gov),
                        Err(err) => {
                            if view.sync_ui.error_message.is_none() {
                                view.sync_ui.error_message =
                                    Some(format!("扫描附件空间占用失败：{err}"));
                            }
                        }
                    }
                } else {
                    view.sync_ui.governance = None;
                }

                cx.notify();
            });
        });
        self._sync_task = Some(task);
    }

    fn submit_pair_cloud_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let vault_id = vault.vault_id;
        let with_json = self.sync_ui.pair_with_json;
        // JSON already carries the server URL; an empty URL lets the daemon use it.
        let (server_url, pairing_code) = if with_json {
            (
                String::new(),
                self.sync_ui
                    .pairing_json_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string(),
            )
        } else {
            (
                self.sync_ui
                    .server_url_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string(),
                self.sync_ui
                    .pairing_code_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string(),
            )
        };
        let raw_dev = self
            .sync_ui
            .device_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let device_name = (!raw_dev.is_empty()).then_some(raw_dev);

        if pairing_code.is_empty() {
            self.sync_ui.error_message = Some(if with_json {
                "请先粘贴服务端输出的配对 JSON".to_string()
            } else {
                "请先粘贴一次性配对码".to_string()
            });
            cx.notify();
            return;
        }

        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        self.sync_ui.notice_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .pair_sync_vault(SyncPairingRequest {
                    vault_id,
                    server_url,
                    pairing_code,
                    device_name,
                    remote_vault_id: None,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(status) => {
                        view.sync_ui.status = Some(status);
                        view.sync_ui
                            .pairing_code_input
                            .update(cx, |i, cx| i.set_value("", window, cx));
                        view.sync_ui
                            .pairing_json_input
                            .update(cx, |i, cx| i.set_value("", window, cx));
                        view.sync_ui.notice_message =
                            Some("已完成设备配对并启动云同步（已执行首次冷启动同步）".to_string());
                        view.refresh_file_tree(window, cx);
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("配对失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
        cx.notify();
    }

    pub(crate) fn trigger_active_sync_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .sync_ui
            .webdav_status
            .as_ref()
            .is_some_and(|st| st.bound)
        {
            self.trigger_webdav_sync_now(window, cx);
        } else {
            self.trigger_cloud_sync_now(window, cx);
        }
    }

    pub(crate) fn trigger_cloud_sync_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        if vault.kind != VaultKind::Notes {
            return;
        }
        let vault_id = vault.vault_id;
        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        self.sync_ui.notice_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.trigger_sync_now(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(rep) => {
                        let summary = format!(
                            "同步完成：上行 {} 项，下行 {} 项，自动合并 {} 项，冲突 {} 项（游标 #{}）",
                            rep.pushed_commits,
                            rep.pulled_changes,
                            rep.auto_merged + rep.auto_composed_rename_edits,
                            rep.conflicts_recorded,
                            rep.applied_cursor,
                        );
                        view.sync_ui.notice_message = Some(summary);
                        if rep.pulled_changes > 0 || rep.bootstrapped || rep.auto_merged > 0 {
                            view.refresh_file_tree(window, cx);
                            view.check_active_document_external_state(window, cx);
                            view.check_active_canvas_external_state(window, cx);
                        }
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("立即同步失败：{err}"));
                        view.refresh_sync_status_lightweight(cx);
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
        cx.notify();
    }

    fn toggle_cloud_sync_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let res = client
                .set_sync_enabled(SyncSetEnabledRequest { vault_id, enabled })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(status) => {
                        view.sync_ui.status = Some(status);
                        view.sync_ui.notice_message = Some(if enabled {
                            "已恢复云同步".to_string()
                        } else {
                            "已暂停云同步（本地未发队列与绑定配置已保留）".to_string()
                        });
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("切换云同步开关失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
        cx.notify();
    }

    fn confirm_unbind_cloud_sync(&mut self, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let revoke = self.sync_ui.revoke_remote_on_unbind;
        self.sync_ui.busy = true;
        self.sync_ui.confirm_unbind = false;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let res = client
                .unbind_sync_vault(SyncUnbindRequest {
                    vault_id,
                    revoke_remote_device: revoke,
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(_) => {
                        view.sync_ui.notice_message =
                            Some("已解除云同步绑定（本地所有笔记与附件均已完整保留）".to_string());
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("解除绑定失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
        cx.notify();
    }

    fn clear_cloud_sync_cache(&mut self, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let res = client.clear_sync_cache(vault_id).await;
            let _ = this.update(cx, |view, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(cleared) => {
                        view.sync_ui.notice_message = Some(format!(
                            "已清理 {} 个本机同步缓存文件，释放 {}（笔记库原件未受任何影响）",
                            cleared.removed_files,
                            format_file_size(cleared.freed_bytes),
                        ));
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("清理本机缓存失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
        cx.notify();
    }

    fn trash_attachment_from_governance(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();
        let path_for_notice = relative_path.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .delete_document(DeleteDocumentRequest {
                    vault_id,
                    relative_path,
                    move_to_trash: true,
                    operation_id: OperationId::new(),
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(_) => {
                        view.sync_ui.notice_message = Some(format!(
                            "已将「{path_for_notice}」移入系统回收站（可随时从回收站撤销还原）"
                        ));
                        view.refresh_file_tree(window, cx);
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message =
                            Some(format!("移入回收站失败（{path_for_notice}）：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
        cx.notify();
    }

    fn open_recovery_original_path(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_active_overlay(window, cx);
        if is_markdown_path(&relative_path) {
            self.request_open_document_at_line(relative_path, None, true, window, cx);
        } else if is_canvas_path(&relative_path) {
            self.open_canvas_now(relative_path, true, window, cx);
        } else {
            self.open_file_preview_now(relative_path, true, window, cx);
        }
    }

    pub(crate) fn open_recovery_preview_now(
        &mut self,
        recovery_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.close_active_overlay(window, cx);
        self.dismiss_inline_block_edit();
        self.graph_open = false;
        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        let seq = self.latest_open_seq;
        self.preview_loading = true;
        self.banner_error = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_recovery_preview(vault_id, recovery_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.latest_open_seq {
                    return;
                }
                view.preview_loading = false;
                match res {
                    Ok(preview) => {
                        let preview_rel = preview.relative_path.clone();
                        view.session = None;
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.file_preview = Some(FilePreviewSession::from_opened(preview));
                        view.sync_active_tab_file_preview(&preview_rel);
                        view.restore_focus(window, cx);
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

    fn resolve_recovery_from_center(
        &mut self,
        recovery_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_recoveries(recovery_id.clone(), window, cx);
        if let Some(id) = recovery_id {
            self.sync_ui.recoveries.retain(|r| r.recovery_id != id);
            self.sync_ui.notice_message = Some("已标记该冲突恢复项为已解决".to_string());
        } else {
            self.sync_ui.recoveries.clear();
            self.sync_ui.notice_message = Some("已将当前库全部恢复项标记为已解决".to_string());
        }
        cx.notify();
    }

    fn test_webdav_sync_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let url = self
            .sync_ui
            .webdav_url_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if url.is_empty() {
            self.sync_ui.error_message = Some("请先填写 WebDAV 服务器地址。".to_string());
            cx.notify();
            return;
        }
        let username = self
            .sync_ui
            .webdav_username_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let pw_raw = self
            .sync_ui
            .webdav_password_input
            .read(cx)
            .value()
            .to_string();
        let remote_path = self
            .sync_ui
            .webdav_remote_path_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let req = WebDavTestConnectionRequest {
            server_url: url,
            username,
            password: (!pw_raw.is_empty()).then_some(pw_raw),
            remote_path,
            fallback_vault_id: Some(vault.vault_id),
            fallback_scope: Some(WebDavCredentialScope::Sync),
        };

        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        self.sync_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.test_webdav_connection(req).await;
            let _ = this.update_in(cx, |view, _window, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(resp) => {
                        let exists_hint = if resp.remote_path_exists {
                            "远端目录已存在"
                        } else {
                            "远端目录将在首次同步时自动创建"
                        };
                        view.sync_ui.notice_message = Some(format!(
                            "WebDAV 连接成功（{} ms · {exists_hint}）",
                            resp.latency_ms
                        ));
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("WebDAV 连接测试失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
    }

    fn submit_configure_webdav_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let url = self
            .sync_ui
            .webdav_url_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if url.is_empty() {
            self.sync_ui.error_message = Some("请先填写 WebDAV 服务器地址。".to_string());
            cx.notify();
            return;
        }
        let username = self
            .sync_ui
            .webdav_username_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let pw_raw = self
            .sync_ui
            .webdav_password_input
            .read(cx)
            .value()
            .to_string();
        let remote_path = self
            .sync_ui
            .webdav_remote_path_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let interval_secs = self
            .sync_ui
            .webdav_interval_input
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(WEBDAV_SYNC_INTERVAL_SECS_DEFAULT);

        let vault_id = vault.vault_id;
        let req = WebDavSyncConfigureRequest {
            vault_id,
            server_url: url,
            username,
            password: (!pw_raw.is_empty()).then_some(pw_raw),
            remote_path,
            enabled: true,
            sync_interval_secs: interval_secs,
        };

        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        self.sync_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.configure_webdav_sync(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(status) => {
                        view.sync_ui.webdav_password_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        view.sync_ui.webdav_status = Some(status);
                        view.sync_ui.notice_message =
                            Some("WebDAV 双向同步已绑定并启动首次同步。".to_string());
                        view.watch_synced_content(vault_id, window, cx);
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("绑定 WebDAV 同步失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
    }

    fn trigger_webdav_sync_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let vault_id = vault.vault_id;
        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        self.sync_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.trigger_webdav_sync_now(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(rep) => {
                        view.sync_ui.notice_message = Some(format!(
                            "WebDAV 同步完成（{} ms）：上传 {} · 下载 {} · 合并 {} · 冲突 {}",
                            rep.elapsed_ms,
                            rep.uploaded,
                            rep.downloaded,
                            rep.merged,
                            rep.conflicts_recorded
                        ));
                        if rep.downloaded > 0 || rep.merged > 0 || rep.deleted_local > 0 {
                            view.refresh_synced_content(window, cx);
                        }
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("WebDAV 同步失败：{err}"));
                        view.refresh_cloud_sync_panel(cx);
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
    }

    fn toggle_webdav_sync_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let req = WebDavSyncSetEnabledRequest {
            vault_id: vault.vault_id,
            enabled,
        };
        self.sync_ui.busy = true;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let res = client.set_webdav_sync_enabled(req).await;
            let _ = this.update(cx, |view, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(st) => {
                        view.sync_ui.webdav_status = Some(st);
                        view.sync_ui.notice_message = Some(if enabled {
                            "已恢复 WebDAV 自动同步。".to_string()
                        } else {
                            "已暂停 WebDAV 自动同步（本地笔记与基线保留）。".to_string()
                        });
                    }
                    Err(err) => {
                        view.sync_ui.error_message =
                            Some(format!("切换 WebDAV 同步状态失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
    }

    fn confirm_unbind_webdav_sync(&mut self, cx: &mut Context<Self>) {
        if self.sync_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let req = WebDavSyncUnbindRequest {
            vault_id: vault.vault_id,
        };
        self.sync_ui.busy = true;
        self.sync_ui.confirm_unbind_webdav = false;
        self.sync_ui.error_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let res = client.unbind_webdav_sync(req).await;
            let _ = this.update(cx, |view, cx| {
                view.sync_ui.busy = false;
                match res {
                    Ok(_) => {
                        view.sync_ui.change_watch = None;
                        view.sync_ui.webdav_status = None;
                        view.sync_ui.notice_message = Some(
                            "已解除 WebDAV 同步绑定，所有本地笔记与附件均原样保留。".to_string(),
                        );
                        view.refresh_cloud_sync_panel(cx);
                    }
                    Err(err) => {
                        view.sync_ui.error_message = Some(format!("解绑 WebDAV 失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._sync_task = Some(task);
    }

    /// Compact pill displayed in the bottom status bar when the active Notes vault is bound
    /// (to either self-hosted sync or WebDAV) or has unresolved conflict recoveries.
    pub(crate) fn status_bar_sync_badge(&self) -> Option<(String, SyncStateKind, String)> {
        if let Some(wst) = self.sync_ui.webdav_status.as_ref().filter(|s| s.bound) {
            let label = if wst.unresolved_recovery_count > 0 {
                format!("同步冲突 {}", wst.unresolved_recovery_count)
            } else {
                match wst.state {
                    SyncStateKind::Syncing => "WebDAV 同步中…".to_string(),
                    SyncStateKind::Paused => "WebDAV 已暂停".to_string(),
                    SyncStateKind::AuthRequired => "WebDAV 凭据失效".to_string(),
                    SyncStateKind::Error => "WebDAV 异常".to_string(),
                    SyncStateKind::Idle => "WebDAV 已同步".to_string(),
                    SyncStateKind::Unbound => return None,
                }
            };
            let mut tip = Vec::new();
            tip.push(format!("WebDAV 同步状态：{}", wst.state.label_zh()));
            if let Some(url) = &wst.server_url {
                tip.push(format!("服务器：{url}"));
            }
            if let Some(path) = &wst.remote_path
                && !path.is_empty()
            {
                tip.push(format!("远端目录：{path}"));
            }
            tip.push(format!(
                "已追踪 {} 个文件 · 冲突恢复 {}",
                wst.tracked_file_count, wst.unresolved_recovery_count
            ));
            if let Some(ts) = wst.last_synced_at_ms {
                tip.push(format!("上次同步：{}", format_relative_time_zh(ts)));
            }
            if let Some(err) = &wst.last_error {
                tip.push(format!("最近错误：{err}"));
            }
            tip.push("点击打开「设置 → 云同步」".to_string());
            return Some((label, wst.state, tip.join("\n")));
        }

        let st = self.sync_ui.status.as_ref()?;
        if !st.bound && st.unresolved_recovery_count == 0 {
            return None;
        }
        let label = if st.unresolved_recovery_count > 0 {
            format!("同步冲突 {}", st.unresolved_recovery_count)
        } else if !st.bound {
            return None;
        } else {
            match st.state {
                SyncStateKind::Syncing => "云同步中…".to_string(),
                SyncStateKind::Paused => "云同步已暂停".to_string(),
                SyncStateKind::AuthRequired => "云同步凭据失效".to_string(),
                SyncStateKind::Error => "云同步异常".to_string(),
                SyncStateKind::Idle => {
                    if st.pending_outbox_count > 0 {
                        format!("待同步 {}", st.pending_outbox_count)
                    } else {
                        "已云同步".to_string()
                    }
                }
                SyncStateKind::Unbound => return None,
            }
        };

        let mut tip = Vec::new();
        tip.push(format!("云同步状态：{}", st.state.label_zh()));
        if let Some(url) = &st.server_url {
            tip.push(format!("服务端：{url}"));
        }
        tip.push(format!(
            "实时通道：{}",
            if st.sse_connected {
                "SSE 已连接"
            } else {
                "轮询兜底"
            }
        ));
        tip.push(format!(
            "游标 #{} · 待发 {} · 冲突恢复 {}",
            st.applied_cursor, st.pending_outbox_count, st.unresolved_recovery_count
        ));
        if let Some(ts) = st.last_synced_at_ms {
            tip.push(format!("上次同步：{}", format_relative_time_zh(ts)));
        }
        if let Some(err) = &st.last_error {
            tip.push(format!("最近错误：{err}"));
        }
        tip.push("点击打开「设置 → 云同步」".to_string());

        Some((label, st.state, tip.join("\n")))
    }

    /// Renders Settings → **云同步** (Pairing + Live Status + Conflict Recovery Center +
    /// Attachment & Local Cache Governance).
    pub(crate) fn render_settings_cloud_sync(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sections: Vec<AnyElement> = Vec::new();

        if let Some(err) = &self.sync_ui.error_message {
            sections.push(
                banner(WeftleafIcon::TriangleAlert, err.clone(), p.status_err).into_any_element(),
            );
        }

        if let Some(notice) = &self.sync_ui.notice_message {
            sections.push(banner(WeftleafIcon::Check, notice.clone(), p.accent).into_any_element());
        }

        let Some(vault) = self.vault.as_ref() else {
            sections.push(
                settings_section_card(
                    "云同步",
                    Some("未打开笔记库"),
                    p,
                    vec![
                        div()
                            .px(px(20.0))
                            .py(px(16.0))
                            .text_size(ui_rem(13.0))
                            .text_color(p.text_secondary)
                            .child("请先打开或创建一个本地笔记库，再配置自托管云同步。")
                            .into_any_element(),
                    ],
                )
                .into_any_element(),
            );
            return div()
                .flex()
                .flex_col()
                .gap(px(22.0))
                .children(sections)
                .into_any_element();
        };

        if vault.kind != VaultKind::Notes {
            sections.push(
                settings_section_card(
                    "云同步",
                    Some("AI 记忆库"),
                    p,
                    vec![
                        div()
                            .px(px(20.0))
                            .py(px(16.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child("当前处于 AI 记忆工作域"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.5))
                                    .text_color(p.text_secondary)
                                    .child("一期云同步（Sync v1）仅同步普通笔记库（Notes），以严格隔离本地开发路径与外部 AI 凭据；请切换回笔记工作域后配置云同步。"),
                            )
                            .into_any_element(),
                    ],
                )
                .into_any_element(),
            );
            return div()
                .flex()
                .flex_col()
                .gap(px(22.0))
                .children(sections)
                .into_any_element();
        }

        // Card 1: Cloud Sync Connection / Pairing
        sections.push(self.render_sync_connection_card(vault.display_name.as_str(), p, cx));

        // Card 2: Conflict & Recovery Center
        sections.push(self.render_conflict_recovery_card(p, cx));

        // Card 3: Attachment & Local Cache Space Governance
        sections.push(self.render_attachment_governance_card(p, cx));

        div()
            .flex()
            .flex_col()
            .gap(px(22.0))
            .children(sections)
            .into_any_element()
    }

    fn render_sync_connection_card(
        &self,
        vault_name: &str,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.sync_ui.busy;
        let bound_status = self.sync_ui.status.as_ref().filter(|st| st.bound);
        let bound_webdav = self.sync_ui.webdav_status.as_ref().filter(|st| st.bound);
        let mono = resolve_mono_font(&self.user_config, cx);
        let with_json = self.sync_ui.pair_with_json;
        let use_webdav = self.sync_ui.use_webdav_tab;

        if let Some(wst) = bound_webdav {
            let state_color = match wst.state {
                SyncStateKind::Idle => p.status_ok,
                SyncStateKind::Syncing => p.accent,
                SyncStateKind::Paused | SyncStateKind::Unbound => p.text_secondary,
                SyncStateKind::AuthRequired | SyncStateKind::Error => p.status_err,
            };
            let last_sync_str = wst
                .last_synced_at_ms
                .map(format_relative_time_zh)
                .unwrap_or_else(|| "尚未完成".to_string());
            let enabled = wst.enabled;

            let hero_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(14.0))
                .px(px(20.0))
                .py(px(16.0))
                .child(icon_tile(WeftleafIcon::Network, state_color))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui_rem(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(vault_name.to_string()),
                                )
                                .child(pill_badge("WebDAV", p.accent_soft, p.accent))
                                .child(status_pill(wst.state.label_zh(), state_color)),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_secondary)
                                .child(format!("上次同步：{last_sync_str}")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::new("webdav-sync-now-btn")
                                .primary()
                                .small()
                                .disabled(busy)
                                .label(if busy { "同步中…" } else { "立即同步" })
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.trigger_webdav_sync_now(window, cx);
                                })),
                        )
                        .child(
                            Switch::new("webdav-sync-enabled-switch")
                                .checked(enabled)
                                .on_click(cx.listener(|view, checked, _, cx| {
                                    view.toggle_webdav_sync_enabled(*checked, cx);
                                })),
                        ),
                )
                .into_any_element();

            let stats_row = div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .px(px(20.0))
                .pb(px(14.0))
                .child(stat_tile(
                    "已追踪文件",
                    format!("{}", wst.tracked_file_count),
                    None,
                    p,
                ))
                .child(stat_tile(
                    "同步周期",
                    format!("{} 秒", wst.sync_interval_secs),
                    None,
                    p,
                ))
                .child(stat_tile(
                    "待处理冲突",
                    format!("{}", wst.unresolved_recovery_count),
                    if wst.unresolved_recovery_count > 0 {
                        Some(p.status_warn)
                    } else {
                        None
                    },
                    p,
                ))
                .into_any_element();

            let details_row = div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(20.0))
                .py(px(12.0))
                .child(copyable_kv_row(
                    "webdav-url-copy",
                    "WebDAV 地址",
                    wst.server_url.clone().unwrap_or_default(),
                    mono.clone(),
                    p,
                    cx,
                ))
                .child(copyable_kv_row(
                    "webdav-path-copy",
                    "远端目录",
                    wst.remote_path
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "/".to_string()),
                    mono.clone(),
                    p,
                    cx,
                ))
                .when_some(wst.last_error.clone(), |el, err| {
                    el.child(banner(WeftleafIcon::TriangleAlert, err, p.status_err))
                })
                .into_any_element();

            let unbind_row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(20.0))
                .py(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_size(ui_rem(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child("解除 WebDAV 同步绑定"),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_secondary)
                                .child(
                                    "仅移除本机 WebDAV 绑定、基线与密码，绝不删除本地或远端笔记。",
                                ),
                        ),
                )
                .child(if self.sync_ui.confirm_unbind_webdav {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::new("webdav-unbind-cancel")
                                .ghost()
                                .small()
                                .label("取消")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.sync_ui.confirm_unbind_webdav = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("webdav-unbind-confirm")
                                .danger()
                                .small()
                                .label("确认解绑")
                                .loading(busy)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.confirm_unbind_webdav_sync(cx);
                                })),
                        )
                        .into_any_element()
                } else {
                    Button::new("webdav-unbind-trigger")
                        .outline()
                        .small()
                        .label("解除绑定…")
                        .disabled(busy)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.sync_ui.confirm_unbind_webdav = true;
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .into_any_element();

            return settings_section_card(
                "WebDAV 双向同步状态",
                Some("支持三方 Markdown 合并 · 冲突保留原扩展名副本"),
                p,
                vec![hero_row, stats_row, details_row, unbind_row],
            )
            .into_any_element();
        }

        if let Some(st) = bound_status {
            let state_color = match st.state {
                SyncStateKind::Idle => p.status_ok,
                SyncStateKind::Syncing => p.accent,
                SyncStateKind::Paused | SyncStateKind::Unbound => p.text_secondary,
                SyncStateKind::AuthRequired | SyncStateKind::Error => p.status_err,
            };
            let channel_badge = if st.sse_connected {
                status_pill("实时通道", p.status_ok)
            } else {
                status_pill("轮询兜底", p.text_secondary)
            };
            let last_sync_str = st
                .last_synced_at_ms
                .map(format_relative_time_zh)
                .unwrap_or_else(|| "尚未完成".to_string());

            let hero_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(14.0))
                .px(px(20.0))
                .py(px(16.0))
                .child(icon_tile(WeftleafIcon::Network, state_color))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui_rem(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(vault_name.to_string()),
                                )
                                .child(status_pill(st.state.label_zh(), state_color))
                                .child(channel_badge),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_secondary)
                                .child(format!("上次同步：{last_sync_str}")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(14.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(ui_rem(12.0))
                                        .text_color(p.text_secondary)
                                        .child("自动同步"),
                                )
                                .child(
                                    Switch::new("sync-enabled-switch")
                                        .checked(st.sync_enabled)
                                        .disabled(busy)
                                        .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                            view.toggle_cloud_sync_enabled(*checked, cx);
                                        })),
                                ),
                        )
                        .child(div().w(px(1.0)).h(px(20.0)).bg(p.border_subtle))
                        .child(
                            labeled_icon_button(
                                "sync-now-btn",
                                WeftleafIcon::RefreshCw,
                                "立即同步",
                                icon_size::BUTTON_LABEL,
                                busy,
                            )
                            .primary()
                            .small()
                            .disabled(busy || !st.sync_enabled)
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.trigger_cloud_sync_now(window, cx);
                                },
                            )),
                        ),
                )
                .into_any_element();

            let conflicts = st.conflict_outbox_count;
            let stats_row = div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .px(px(20.0))
                .py(px(14.0))
                .child(stat_tile(
                    "待发队列",
                    format!("{} 条", st.pending_outbox_count),
                    None,
                    p,
                ))
                .child(stat_tile(
                    "待处理冲突",
                    format!("{conflicts} 条"),
                    (conflicts > 0).then_some(p.status_warn),
                    p,
                ))
                .child(stat_tile(
                    "同步游标",
                    format!("#{}", st.applied_cursor),
                    None,
                    p,
                ))
                .child(stat_tile(
                    "加密模式",
                    st.enc_mode
                        .clone()
                        .unwrap_or_else(|| "plain_v1".to_string()),
                    None,
                    p,
                ))
                .into_any_element();

            let dash = || "—".to_string();
            let kv = [
                ("服务端地址", st.server_url.clone().unwrap_or_else(dash)),
                (
                    "远端库 ID",
                    st.remote_vault_id
                        .map(|v| v.to_string())
                        .unwrap_or_else(dash),
                ),
                ("设备 ID", st.device_id.clone().unwrap_or_else(dash)),
            ];
            let mut details = div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(20.0))
                .py(px(10.0));
            for (i, (label, value)) in kv.into_iter().enumerate() {
                details = details.child(copyable_kv_row(
                    ("sync-kv-copy", i),
                    label,
                    value,
                    mono.clone(),
                    p,
                    cx,
                ));
            }
            let details_row = details
                .when_some(st.last_error.clone(), |el, err| {
                    el.child(div().pt(px(8.0)).child(banner(
                        WeftleafIcon::TriangleAlert,
                        format!("最近同步错误：{err}"),
                        p.status_err,
                    )))
                })
                .into_any_element();

            let unbind_row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(20.0))
                .py(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_size(ui_rem(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child("解除云同步绑定"),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_secondary)
                                .child("仅移除本机同步绑定与凭据，绝不删除任何本地 Markdown 笔记或附件原件。"),
                        ),
                )
                .child(if self.sync_ui.confirm_unbind {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::new("sync-unbind-cancel")
                                .ghost()
                                .small()
                                .label("取消")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.sync_ui.confirm_unbind = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("sync-unbind-confirm")
                                .danger()
                                .small()
                                .label("确认解绑")
                                .loading(busy)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.confirm_unbind_cloud_sync(cx);
                                })),
                        )
                        .into_any_element()
                } else {
                    Button::new("sync-unbind-trigger")
                        .outline()
                        .small()
                        .label("解除绑定…")
                        .disabled(busy)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.sync_ui.confirm_unbind = true;
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .into_any_element();

            return settings_section_card(
                "云同步状态",
                Some("本地文件优先 · 后台自动防抖同步"),
                p,
                vec![hero_row, stats_row, details_row, unbind_row],
            )
            .into_any_element();
        }

        // Unbound state: choose between Self-Hosted Cloud Sync and WebDAV bi-directional sync.
        let provider_switch_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(12.0))
            .child(
                div()
                    .text_size(ui_rem(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child("同步方式（同一笔记库二选一）"),
            )
            .child(
                Segmented::new("sync-provider-mode", p)
                    .compact()
                    .item(
                        "自托管服务",
                        cx.listener(|view, _, _, cx| {
                            view.sync_ui.use_webdav_tab = false;
                            cx.notify();
                        }),
                    )
                    .item(
                        "WebDAV 双向同步",
                        cx.listener(|view, _, _, cx| {
                            view.sync_ui.use_webdav_tab = true;
                            cx.notify();
                        }),
                    )
                    .selected(Some(if use_webdav { 1 } else { 0 })),
            )
            .into_any_element();

        if use_webdav {
            let webdav_form = div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .px(px(20.0))
                .py(px(14.0))
                .child(form_field(
                    "WebDAV 服务器地址",
                    "支持坚果云、Nextcloud、群晖、Alist 等标准 RFC 4918 服务",
                    Input::new(&self.sync_ui.webdav_url_input).small(),
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(div().flex_1().child(form_field(
                            "用户名",
                            "WebDAV 账号或邮箱",
                            Input::new(&self.sync_ui.webdav_username_input).small(),
                            p,
                        )))
                        .child(div().flex_1().child(form_field(
                            "应用密码",
                            "独立保存于本机配置目录",
                            Input::new(&self.sync_ui.webdav_password_input).small(),
                            p,
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(div().flex_1().child(form_field(
                            "远端同步目录",
                            "例如 Weftleaf/Notes",
                            Input::new(&self.sync_ui.webdav_remote_path_input).small(),
                            p,
                        )))
                        .child(div().flex_1().child(form_field(
                            "轮询间隔（秒）",
                            "30–86400 秒，本地编辑自动防抖上行",
                            Input::new(&self.sync_ui.webdav_interval_input).small(),
                            p,
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            Button::new("webdav-test-conn-btn")
                                .outline()
                                .small()
                                .disabled(busy)
                                .label("测试连接")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.test_webdav_sync_connection(window, cx);
                                })),
                        )
                        .child(
                            Button::new("webdav-configure-submit-btn")
                                .primary()
                                .small()
                                .disabled(busy)
                                .label(if busy { "连接中…" } else { "绑定并开启 WebDAV 同步" })
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.submit_configure_webdav_sync(window, cx);
                                })),
                        ),
                )
                .child(banner(
                    WeftleafIcon::Eye,
                    format!("目标本地库：{vault_name} · 双向同步跳过 .weftleaf/ 内部目录，Markdown 并发修改支持自动三方合并，冲突时保留原扩展名副本。"),
                    p.text_secondary,
                ))
                .into_any_element();

            return settings_section_card(
                "连接同步服务",
                Some("支持自托管服务与标准 WebDAV 双向同步"),
                p,
                vec![provider_switch_row, webdav_form],
            )
            .into_any_element();
        }

        // Unbound state (Self-Hosted): guided pairing steps + explicit privacy notice.
        let step_server = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(step_title(1, "在服务端生成一次性配对码", p))
            .child(div().ml(px(30.0)).child(copyable_kv_row(
                "sync-pair-cmd-copy",
                "命令",
                "weftleaf-server pair --vault <name>".to_string(),
                mono.clone(),
                p,
                cx,
            )))
            .into_any_element();

        let step_form = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(step_title(2, "填写配对信息", p))
            .child(
                div()
                    .ml(px(30.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        Segmented::new("sync-pair-mode", p)
                            .compact()
                            .item(
                                "配对 JSON",
                                cx.listener(|view, _, _, cx| {
                                    view.sync_ui.pair_with_json = true;
                                    cx.notify();
                                }),
                            )
                            .item(
                                "配对码",
                                cx.listener(|view, _, _, cx| {
                                    view.sync_ui.pair_with_json = false;
                                    cx.notify();
                                }),
                            )
                            .selected(Some(if with_json { 0 } else { 1 })),
                    )
                    .when(with_json, |d| {
                        let json_input = self.sync_ui.pairing_json_input.clone();
                        d.child(form_field(
                            "配对 JSON",
                            "粘贴 `weftleaf-server pair` 输出的 JSON，已包含服务端地址",
                            Textarea::new(&self.sync_ui.pairing_json_input)
                                .small()
                                .w_full()
                                .font_family(mono.clone())
                                .on_paste(move |clipboard, window, cx| {
                                    let Some(pretty) =
                                        clipboard.text().and_then(|t| pretty_json(&t))
                                    else {
                                        return false;
                                    };
                                    json_input.update(cx, |i, cx| i.set_value(pretty, window, cx));
                                    true
                                }),
                            p,
                        ))
                    })
                    .when(!with_json, |d| {
                        d.child(form_field(
                            "一次性配对码",
                            "服务端 pair 命令输出的配对码",
                            Input::new(&self.sync_ui.pairing_code_input).small(),
                            p,
                        ))
                        .child(form_field(
                            "服务端地址",
                            "例如 https://sync.example.com",
                            Input::new(&self.sync_ui.server_url_input).small(),
                            p,
                        ))
                    })
                    .child(form_field(
                        "本机设备名称",
                        "可选，便于在服务端识别与撤销",
                        Input::new(&self.sync_ui.device_name_input).small(),
                        p,
                    )),
            )
            .into_any_element();

        let step_submit = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(step_title(3, "配对并开启同步", p))
                    .child(
                        labeled_icon_button(
                            "sync-pair-submit",
                            WeftleafIcon::Network,
                            "配对并开启同步",
                            icon_size::BUTTON_LABEL,
                            busy,
                        )
                        .primary()
                        .small()
                        .disabled(busy)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.submit_pair_cloud_sync(window, cx);
                        })),
                    ),
            )
            .child(
                div()
                    .ml(px(30.0))
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "目标本地库：{vault_name} · 配对后立即执行首次同步"
                    )),
            )
            .child(div().ml(px(30.0)).child(banner(
                WeftleafIcon::Eye,
                "隐私边界：一期为显式开启的「可信自托管模式」（HTTPS 传输 + 可撤销设备令牌 + Vault 级隔离），自托管服务器管理员可读库内数据；二期将按协议预留支持端到端加密（E2EE）。".to_string(),
                p.text_secondary,
            )))
            .into_any_element();

        settings_section_card(
            "连接同步服务",
            Some("支持自托管服务与标准 WebDAV 双向同步"),
            p,
            vec![provider_switch_row, step_server, step_form, step_submit],
        )
        .into_any_element()
    }

    fn render_conflict_recovery_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let recoveries = &self.sync_ui.recoveries;
        let mut rows: Vec<AnyElement> = Vec::new();

        if recoveries.is_empty() {
            rows.push(
                empty_state(
                    WeftleafIcon::Check,
                    p.status_ok,
                    "没有待处理的冲突",
                    "多端修改不同段落会自动无损合并；有歧义的文本冲突与二进制冲突会保留原扩展名副本在此列出。",
                    p,
                )
                .into_any_element(),
            );
        } else {
            rows.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(20.0))
                    .py(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(status_pill(
                                format!("{} 条待处理", recoveries.len()),
                                p.status_warn,
                            ))
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("冲突副本保存在 `.weftleaf/recovery/`，可先预览比对后再标记解决"),
                            ),
                    )
                    .child(
                        labeled_icon_button(
                            "sync-resolve-all-recoveries",
                            WeftleafIcon::Check,
                            "全部标记已解决",
                            icon_size::BUTTON_LABEL,
                            false,
                        )
                        .outline()
                        .small()
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.resolve_recovery_from_center(None, window, cx);
                            })),
                    )
                    .into_any_element(),
            );

            for (idx, rec) in recoveries.iter().enumerate() {
                let kind_label = match rec.kind {
                    RecoveryKind::ConflictCopy => "冲突副本",
                    RecoveryKind::Draft => "未保存草稿",
                    RecoveryKind::UnfinishedOperation => "未完成写入恢复",
                };
                let kind_color = match rec.kind {
                    RecoveryKind::ConflictCopy | RecoveryKind::UnfinishedOperation => p.status_warn,
                    RecoveryKind::Draft => p.accent,
                };
                let rel_path = rec.relative_path.clone();
                let rec_id_preview = rec.recovery_id.clone();
                let rec_id_resolve = rec.recovery_id.clone();
                let saved_time = format_relative_time_zh(rec.saved_at_unix_ms);
                let recovery_file_name = std::path::Path::new(&rec.recovery_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| rec.recovery_id.clone());

                rows.push(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .px(px(20.0))
                        .py(px(11.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(status_pill(kind_label, kind_color))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui_rem(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_primary)
                                                .child(rec.relative_path.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(ui_rem(11.5))
                                        .text_color(p.text_secondary)
                                        .child(format!(
                                            "副本：{recovery_file_name} · 记录于 {saved_time}"
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    labeled_icon_button(
                                        ("rec-open-orig", idx),
                                        WeftleafIcon::FileText,
                                        "原文件",
                                        icon_size::BUTTON_LABEL,
                                        false,
                                    )
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.open_recovery_original_path(
                                                rel_path.clone(),
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    labeled_icon_button(
                                        ("rec-preview-copy", idx),
                                        WeftleafIcon::Eye,
                                        "预览副本",
                                        icon_size::BUTTON_LABEL,
                                        false,
                                    )
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.open_recovery_preview_now(
                                                rec_id_preview.clone(),
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    labeled_icon_button(
                                        ("rec-resolve-one", idx),
                                        WeftleafIcon::Check,
                                        "已解决",
                                        icon_size::BUTTON_LABEL,
                                        false,
                                    )
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.resolve_recovery_from_center(
                                                Some(rec_id_resolve.clone()),
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        settings_section_card(
            "冲突恢复中心",
            Some("保留原扩展名的双版本冲突保护"),
            p,
            rows,
        )
        .into_any_element()
    }

    fn render_attachment_governance_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.sync_ui.busy;
        let mut rows: Vec<AnyElement> = Vec::new();

        let Some(gov) = self.sync_ui.governance.as_ref() else {
            rows.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .pr(px(20.0))
                    .child(
                        empty_state(
                            WeftleafIcon::Database,
                            p.accent,
                            "附件与缓存占用",
                            if self.sync_ui.governance_loading {
                                "正在统计本机同步缓存与库内附件原件占用…"
                            } else {
                                "扫描当前笔记库的附件原件与本机缓存占用。"
                            },
                            p,
                        )
                        .flex_1(),
                    )
                    .child(
                        labeled_icon_button(
                            "gov-refresh-empty",
                            WeftleafIcon::RefreshCw,
                            "扫描",
                            icon_size::BUTTON_LABEL,
                            false,
                        )
                        .outline()
                        .small()
                        .loading(self.sync_ui.governance_loading)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.refresh_cloud_sync_panel(cx);
                        })),
                    )
                    .into_any_element(),
            );
            return settings_section_card(
                "附件与空间治理",
                Some("严格区分「本机可清缓存」与「库中原件」"),
                p,
                rows,
            )
            .into_any_element();
        };

        // Row 1: Strict separation of Evictable Local Cache vs Vault Originals
        let summary_row = div()
            .flex()
            .flex_row()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(12.0))
                    .rounded(radius::MD)
                    .bg(p.sidebar_bg)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_rem(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("本机可清缓存"),
                            )
                            .child(
                                Button::new("gov-clear-cache")
                                    .outline()
                                    .xsmall()
                                    .label("清理缓存")
                                    .disabled(busy || gov.evictable_cache_files == 0)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.clear_cloud_sync_cache(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text_primary)
                            .child(format_file_size(gov.evictable_cache_bytes)),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "{} 个可淘汰缓存/下载临时文件，清理绝不删库中原件",
                                gov.evictable_cache_files
                            )),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(12.0))
                    .rounded(radius::MD)
                    .bg(p.sidebar_bg)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_rem(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("库中原件占用"),
                            )
                            .child(
                                Button::new("gov-rescan")
                                    .ghost()
                                    .xsmall()
                                    .label("刷新")
                                    .loading(self.sync_ui.governance_loading)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_cloud_sync_panel(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text_primary)
                            .child(format_file_size(gov.vault_attachment_bytes)),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "{} 个附件原件 · 重复可省 {} · 未被正文引用 {} 个",
                                gov.vault_attachment_count,
                                format_file_size(gov.duplicate_reclaimable_bytes),
                                gov.unreferenced_attachment_count
                            )),
                    ),
            )
            .into_any_element();
        rows.push(summary_row);

        // Row 2: Filter bar + safety disclaimer
        let active_filter = self.sync_ui.attachment_filter;
        let filter_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .px(px(20.0))
            .py(px(10.0))
            .child(div().flex().flex_row().items_center().gap(px(6.0)).child({
                let mut seg = Segmented::new("gov-filter", p).compact();
                for &f in AttachmentFilter::ALL.iter() {
                    seg = seg.item(
                        f.label_zh(),
                        cx.listener(move |view, _, _, cx| {
                            view.sync_ui.attachment_filter = f;
                            cx.notify();
                        }),
                    );
                }
                seg.selected(
                    AttachmentFilter::ALL
                        .iter()
                        .position(|&f| f == active_filter),
                )
            }))
            .child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child("零反链不等于可删除；清理原件均走系统回收站（可撤销）"),
            )
            .into_any_element();
        rows.push(filter_row);

        let filtered = filter_governance_entries(&gov.entries, active_filter);
        if filtered.is_empty() {
            rows.push(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("当前筛选条件下没有附件原件。")
                    .into_any_element(),
            );
        } else {
            let max_shown = 30usize;
            for (idx, item) in filtered.iter().take(max_shown).enumerate() {
                let preview_path = item.relative_path.clone();
                let trash_path = item.relative_path.clone();
                let ref_badge = if item.referenced_by_count == 0 {
                    pill_badge("未被正文引用", p.selected_bg, p.text_secondary)
                } else {
                    status_pill(format!("被 {} 篇引用", item.referenced_by_count), p.accent)
                };

                rows.push(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .px(px(20.0))
                        .py(px(9.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui_rem(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_primary)
                                                .child(item.relative_path.clone()),
                                        )
                                        .child(ref_badge)
                                        .when(item.duplicate_group_size > 1, |el| {
                                            el.child(status_pill(
                                                format!("重复 ×{}", item.duplicate_group_size),
                                                p.status_warn,
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(ui_rem(11.5))
                                        .text_color(p.text_secondary)
                                        .child(format!(
                                            "{} · {}",
                                            format_file_size(item.size_bytes),
                                            &item.blake3_hash[..item.blake3_hash.len().min(15)]
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    labeled_icon_button(
                                        ("gov-preview", idx),
                                        WeftleafIcon::Eye,
                                        "预览",
                                        icon_size::BUTTON_LABEL,
                                        false,
                                    )
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.close_active_overlay(window, cx);
                                            view.open_file_preview_now(
                                                preview_path.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    labeled_icon_button(
                                        ("gov-trash", idx),
                                        WeftleafIcon::Archive,
                                        "移入回收站",
                                        icon_size::BUTTON_LABEL,
                                        false,
                                    )
                                    .ghost()
                                    .xsmall()
                                    .disabled(busy)
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.trash_attachment_from_governance(
                                                trash_path.clone(),
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                        .into_any_element(),
                );
            }
            if filtered.len() > max_shown || gov.truncated {
                rows.push(
                    div()
                        .px(px(20.0))
                        .py(px(10.0))
                        .text_size(ui_rem(11.5))
                        .text_color(p.text_secondary)
                        .child(format!(
                            "按体积倒序仅展示前 {} 项（共 {} 项{}）",
                            max_shown.min(filtered.len()),
                            filtered.len(),
                            if gov.truncated {
                                "，已达单次扫描上限"
                            } else {
                                ""
                            }
                        ))
                        .into_any_element(),
                );
            }
        }

        settings_section_card(
            "附件与空间治理",
            Some("严格区分「本机可清缓存」与「库中原件」"),
            p,
            rows,
        )
        .into_any_element()
    }
}

/// Tinted inline message box (errors, notices, privacy hints).
pub(crate) fn banner(icon: WeftleafIcon, text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(9.0))
        .rounded(radius::MD)
        .bg(color.opacity(0.08))
        .border_1()
        .border_color(color.opacity(0.24))
        .text_size(ui_rem(12.0))
        .text_color(color)
        .child(
            div()
                .flex_none()
                .pt(px(1.0))
                .child(sized_icon(icon, icon_size::BADGE)),
        )
        .child(div().min_w_0().flex_1().child(text.into()))
}

/// Rounded tinted square holding a section icon (status hero, empty states).
pub(crate) fn icon_tile(icon: WeftleafIcon, color: Hsla) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(40.0))
        .rounded(radius::MD)
        .bg(color.opacity(0.12))
        .text_color(color)
        .child(sized_icon(icon, 20.0))
}

/// Compact metric tile: small caption above a bold value.
pub(crate) fn stat_tile(
    label: &'static str,
    value: impl Into<SharedString>,
    emphasis: Option<Hsla>,
    p: WeftleafPalette,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(radius::MD)
        .bg(emphasis.map_or(p.sidebar_bg, |c| c.opacity(0.08)))
        .border_1()
        .border_color(emphasis.map_or(p.border_subtle, |c| c.opacity(0.3)))
        .child(
            div()
                .text_size(ui_rem(11.5))
                .text_color(p.text_secondary)
                .child(label),
        )
        .child(
            div()
                .truncate()
                .text_size(ui_rem(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(emphasis.unwrap_or(p.text_primary))
                .child(value.into()),
        )
}

/// `label   value-in-mono   [copy]` row; copying a placeholder dash is disabled.
fn copyable_kv_row(
    id: impl Into<ElementId>,
    label: &'static str,
    value: String,
    mono: SharedString,
    p: WeftleafPalette,
    cx: &mut Context<WeftleafApp>,
) -> AnyElement {
    let copy_value = value.clone();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .py(px(3.0))
        .child(
            div()
                .flex_none()
                .w(px(76.0))
                .text_size(ui_rem(12.0))
                .text_color(p.text_secondary)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(radius::SM)
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border_subtle)
                .truncate()
                .font_family(mono)
                .text_size(ui_rem(12.0))
                .text_color(p.text_primary)
                .child(value.clone()),
        )
        .child(
            status_bar_icon_button(id, WeftleafIcon::Copy, format!("复制{label}"))
                .disabled(value == "—")
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_value.clone()));
                    view.sync_ui.notice_message = Some(format!("已复制{label}"));
                    cx.notify();
                })),
        )
        .into_any_element()
}

/// Numbered step heading for the pairing guide.
fn step_title(step: u8, title: &'static str, p: WeftleafPalette) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(20.0))
                .rounded_full()
                .bg(p.accent_soft)
                .border_1()
                .border_color(p.accent.opacity(0.3))
                .text_size(ui_rem(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent)
                .child(step.to_string()),
        )
        .child(
            div()
                .text_size(ui_rem(13.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_primary)
                .child(title),
        )
}

/// Label + hint line above an input.
/// Pretty-prints pasted pairing JSON; `None` keeps the default paste for non-JSON text.
fn pretty_json(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    serde_json::to_string_pretty(&value).ok()
}

pub(crate) fn form_field(
    label: &'static str,
    hint: impl Into<SharedString>,
    input: impl IntoElement,
    p: WeftleafPalette,
) -> Div {
    let hint_text: SharedString = hint.into();
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(label),
                )
                .when(!hint_text.is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(hint_text),
                    )
                }),
        )
        .child(input)
}

/// Centered-left empty state with an icon tile, title and explanation.
pub(crate) fn empty_state(
    icon: WeftleafIcon,
    color: Hsla,
    title: &'static str,
    description: &'static str,
    p: WeftleafPalette,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(14.0))
        .px(px(20.0))
        .py(px(16.0))
        .child(icon_tile(icon, color))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .text_size(ui_rem(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child(description),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn governance_filter_separates_duplicates_and_unreferenced_cleanly() {
        let entries = vec![
            AttachmentGovernanceEntry {
                source_id: None,
                relative_path: "assets/used.png".to_string(),
                size_bytes: 1000,
                blake3_hash: "b3:aaa".to_string(),
                modified_unix_ms: None,
                referenced_by_count: 2,
                duplicate_group_size: 1,
                materialized_locally: true,
            },
            AttachmentGovernanceEntry {
                source_id: None,
                relative_path: "assets/dup-a.png".to_string(),
                size_bytes: 2000,
                blake3_hash: "b3:bbb".to_string(),
                modified_unix_ms: None,
                referenced_by_count: 1,
                duplicate_group_size: 2,
                materialized_locally: true,
            },
            AttachmentGovernanceEntry {
                source_id: None,
                relative_path: "assets/orphan.pdf".to_string(),
                size_bytes: 3000,
                blake3_hash: "b3:ccc".to_string(),
                modified_unix_ms: None,
                referenced_by_count: 0,
                duplicate_group_size: 1,
                materialized_locally: true,
            },
        ];

        assert_eq!(
            filter_governance_entries(&entries, AttachmentFilter::All).len(),
            3
        );
        let dups = filter_governance_entries(&entries, AttachmentFilter::Duplicates);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].relative_path, "assets/dup-a.png");

        let unref = filter_governance_entries(&entries, AttachmentFilter::Unreferenced);
        assert_eq!(unref.len(), 1);
        assert_eq!(unref[0].relative_path, "assets/orphan.pdf");
    }

    #[test]
    fn sync_cursor_advanced_detects_cursor_and_epoch_changes() {
        let base = SyncBindingStatus {
            vault_id: weftleaf_core::VaultId::new(),
            bound: true,
            state: SyncStateKind::Idle,
            sync_enabled: true,
            server_url: Some("https://paper.ariember.com".to_string()),
            server_id: Some("srv_1".to_string()),
            remote_vault_id: Some(weftleaf_core::VaultId::new()),
            device_id: Some("dev_1".to_string()),
            vault_epoch: Some("ep_1".to_string()),
            enc_mode: Some("plain_v1".to_string()),
            applied_cursor: 5,
            sse_connected: true,
            pending_outbox_count: 0,
            conflict_outbox_count: 0,
            unresolved_recovery_count: 0,
            last_synced_at_ms: None,
            last_error: None,
        };
        assert!(!sync_cursor_advanced(None, &base));
        assert!(!sync_cursor_advanced(Some(&base), &base));

        let mut next_cursor = base.clone();
        next_cursor.applied_cursor = 6;
        assert!(sync_cursor_advanced(Some(&base), &next_cursor));

        let mut next_epoch = base.clone();
        next_epoch.vault_epoch = Some("ep_2".to_string());
        assert!(sync_cursor_advanced(Some(&base), &next_epoch));

        let mut unbound = base.clone();
        unbound.bound = false;
        assert!(!sync_cursor_advanced(Some(&unbound), &next_cursor));
    }

    #[test]
    fn window_size_changed_ignores_move_only_and_subpixel_jitter() {
        use crate::views::window_size_changed;

        assert!(window_size_changed(None, None, 1280.0, 800.0));
        assert!(!window_size_changed(
            Some(1280.0),
            Some(800.0),
            1280.0,
            800.0
        ));
        assert!(!window_size_changed(
            Some(1280.0),
            Some(800.0),
            1280.4,
            799.6
        ));
        assert!(window_size_changed(
            Some(1280.0),
            Some(800.0),
            1281.0,
            800.0
        ));
        assert!(window_size_changed(
            Some(1280.0),
            Some(800.0),
            1280.0,
            798.5
        ));
    }
}
