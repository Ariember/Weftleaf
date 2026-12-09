//! Settings → **备份与恢复** panel: local & WebDAV ZIP64 backup creation, scheduled
//! automatic backups with retention rotation, and safe restore (`NewVault` or
//! `OverwriteExisting` with mandatory pre-restore safety backup).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, ElementId, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, SharedString, Styled as _, Window, div, px,
};
use weftleaf_core::{
    BACKUP_INTERVAL_MINUTES_DEFAULT, BACKUP_MAX_RETENTION_DEFAULT, BackupConfig, BackupLocation,
    BackupRecord, BackupRestoreMode, BackupTargetKind, BackupTriggerKind, ConfigureBackupRequest,
    CreateBackupRequest, DeleteBackupRequest, ListBackupsRequest, ListBackupsResponse,
    RestoreBackupRequest, WebDavCredentialScope, WebDavTestConnectionRequest, format_file_size,
};

use crate::ai_bindings_ui::format_relative_time_zh;
use crate::icons::{WeftleafIcon, icon_size, sized_icon};
use crate::settings_panel::{pill_badge, settings_section_card, status_pill};
use crate::sync_ui::{banner, empty_state, form_field, icon_tile, stat_tile};
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::ui::Segmented;
use crate::view_models::{ActiveOverlay, SettingsSection};
use crate::views::WeftleafApp;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingBackupAction {
    pub location: BackupLocation,
    pub backup_id: String,
    pub file_name: String,
}

/// UI state owned by [`WeftleafApp`] for Settings → 备份与恢复.
pub struct BackupUiState {
    pub config: Option<BackupConfig>,
    pub backups: Option<ListBackupsResponse>,
    pub draft_enabled: bool,
    pub draft_target: BackupTargetKind,
    pub draft_include_attachments: bool,
    pub local_dir_input: Entity<InputState>,
    pub interval_minutes_input: Entity<InputState>,
    pub max_retention_input: Entity<InputState>,
    pub webdav_url_input: Entity<InputState>,
    pub webdav_username_input: Entity<InputState>,
    pub webdav_password_input: Entity<InputState>,
    pub webdav_remote_path_input: Entity<InputState>,
    pub restore_target_dir_input: Entity<InputState>,
    pub restore_new_name_input: Entity<InputState>,
    pub pending_restore_new_vault: Option<PendingBackupAction>,
    pub pending_restore_overwrite: Option<PendingBackupAction>,
    pub pending_delete: Option<PendingBackupAction>,
    pub loading: bool,
    pub busy: bool,
    pub error_message: Option<String>,
    pub notice_message: Option<String>,
}

impl BackupUiState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let local_dir_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("留空使用默认配置目录（不可放在笔记库内部）")
        });
        let interval_minutes_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(BACKUP_INTERVAL_MINUTES_DEFAULT.to_string())
                .placeholder("例如 1440（24 小时，范围 15–43200）")
        });
        let max_retention_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(BACKUP_MAX_RETENTION_DEFAULT.to_string())
                .placeholder("例如 10（范围 1–200）")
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
                .placeholder("应用密码（留空则保留已保存密码）")
        });
        let webdav_remote_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("Weftleaf/Backups")
                .placeholder("远端备份目录，例如 Weftleaf/Backups")
        });
        let restore_target_dir_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("选择或输入一个空目录路径作为新笔记库目录")
        });
        let restore_new_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选新库显示名称（留空沿用原名称）")
        });

        Self {
            config: None,
            backups: None,
            draft_enabled: false,
            draft_target: BackupTargetKind::Local,
            draft_include_attachments: true,
            local_dir_input,
            interval_minutes_input,
            max_retention_input,
            webdav_url_input,
            webdav_username_input,
            webdav_password_input,
            webdav_remote_path_input,
            restore_target_dir_input,
            restore_new_name_input,
            pending_restore_new_vault: None,
            pending_restore_overwrite: None,
            pending_delete: None,
            loading: false,
            busy: false,
            error_message: None,
            notice_message: None,
        }
    }

    pub fn clear_for_vault_switch(&mut self) {
        self.config = None;
        self.backups = None;
        self.pending_restore_new_vault = None;
        self.pending_restore_overwrite = None;
        self.pending_delete = None;
        self.error_message = None;
        self.notice_message = None;
    }

    pub fn sync_inputs_from_config(
        &mut self,
        cfg: &BackupConfig,
        window: &mut Window,
        cx: &mut Context<WeftleafApp>,
    ) {
        self.draft_enabled = cfg.enabled;
        self.draft_target = cfg.target_kind;
        self.draft_include_attachments = cfg.include_attachments;
        self.local_dir_input.update(cx, |input, cx| {
            input.set_value(cfg.local_dir.clone(), window, cx);
        });
        self.interval_minutes_input.update(cx, |input, cx| {
            input.set_value(cfg.interval_minutes.to_string(), window, cx);
        });
        self.max_retention_input.update(cx, |input, cx| {
            input.set_value(cfg.max_retention.to_string(), window, cx);
        });
        self.webdav_url_input.update(cx, |input, cx| {
            input.set_value(cfg.webdav_url.clone().unwrap_or_default(), window, cx);
        });
        self.webdav_username_input.update(cx, |input, cx| {
            input.set_value(cfg.webdav_username.clone().unwrap_or_default(), window, cx);
        });
        self.webdav_password_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.webdav_remote_path_input.update(cx, |input, cx| {
            input.set_value(
                cfg.webdav_remote_path
                    .clone()
                    .unwrap_or_else(|| "Weftleaf/Backups".to_string()),
                window,
                cx,
            );
        });
    }
}

impl WeftleafApp {
    pub(crate) fn open_settings_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.settings_section = SettingsSection::Backup;
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.refresh_backup_panel(window, cx);
        cx.notify();
    }

    pub(crate) fn refresh_backup_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault) = self.vault.as_ref() else {
            self.backup_ui.clear_for_vault_switch();
            return;
        };
        let vault_id = vault.vault_id;
        self.latest_backup_seq = self.latest_backup_seq.saturating_add(1);
        let seq = self.latest_backup_seq;
        self.backup_ui.loading = true;
        self.backup_ui.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let cfg_res = client.get_backup_config(vault_id).await;
            let list_res = client
                .list_backups(ListBackupsRequest {
                    vault_id,
                    include_webdav: true,
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                if view.latest_backup_seq != seq
                    || view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id)
                {
                    return;
                }
                view.backup_ui.loading = false;
                match cfg_res {
                    Ok(cfg) => {
                        view.backup_ui.sync_inputs_from_config(&cfg, window, cx);
                        view.backup_ui.config = Some(cfg);
                    }
                    Err(err) => {
                        view.backup_ui.error_message = Some(format!("加载备份配置失败：{err}"));
                    }
                }
                match list_res {
                    Ok(list) => {
                        view.backup_ui.backups = Some(list);
                    }
                    Err(err) => {
                        if view.backup_ui.error_message.is_none() {
                            view.backup_ui.error_message = Some(format!("加载备份列表失败：{err}"));
                        }
                    }
                }
                cx.notify();
            });
        });
        self._backup_task = Some(task);
    }

    fn pick_backup_local_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择本地备份目录".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |view, window, cx| {
                    view.backup_ui.local_dir_input.update(cx, |input, cx| {
                        input.set_value(dir_str, window, cx);
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn pick_restore_target_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择恢复为新笔记库的目标目录".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |view, window, cx| {
                    view.backup_ui
                        .restore_target_dir_input
                        .update(cx, |input, cx| {
                            input.set_value(dir_str, window, cx);
                        });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save_backup_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let vault_id = vault.vault_id;
        let local_dir = self
            .backup_ui
            .local_dir_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let interval_minutes = self
            .backup_ui
            .interval_minutes_input
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(BACKUP_INTERVAL_MINUTES_DEFAULT);
        let max_retention = self
            .backup_ui
            .max_retention_input
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(BACKUP_MAX_RETENTION_DEFAULT);
        let webdav_url_raw = self
            .backup_ui
            .webdav_url_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let webdav_user_raw = self
            .backup_ui
            .webdav_username_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let webdav_pw_raw = self
            .backup_ui
            .webdav_password_input
            .read(cx)
            .value()
            .to_string();
        let webdav_path_raw = self
            .backup_ui
            .webdav_remote_path_input
            .read(cx)
            .value()
            .trim()
            .to_string();

        let req = ConfigureBackupRequest {
            vault_id,
            enabled: self.backup_ui.draft_enabled,
            target_kind: self.backup_ui.draft_target,
            local_dir,
            include_attachments: self.backup_ui.draft_include_attachments,
            interval_minutes,
            max_retention,
            webdav_url: (!webdav_url_raw.is_empty()).then_some(webdav_url_raw),
            webdav_username: (!webdav_user_raw.is_empty()).then_some(webdav_user_raw),
            webdav_password: (!webdav_pw_raw.is_empty()).then_some(webdav_pw_raw),
            webdav_remote_path: (!webdav_path_raw.is_empty()).then_some(webdav_path_raw),
            clear_webdav_password: false,
        };

        self.backup_ui.busy = true;
        self.backup_ui.error_message = None;
        self.backup_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.configure_backup(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.backup_ui.busy = false;
                match res {
                    Ok(cfg) => {
                        view.backup_ui.sync_inputs_from_config(&cfg, window, cx);
                        view.backup_ui.config = Some(cfg);
                        view.backup_ui.notice_message = Some("备份策略已保存。".to_string());
                        view.refresh_backup_panel(window, cx);
                    }
                    Err(err) => {
                        view.backup_ui.error_message = Some(format!("保存备份策略失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._backup_task = Some(task);
    }

    fn test_backup_webdav_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let url = self
            .backup_ui
            .webdav_url_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if url.is_empty() {
            self.backup_ui.error_message = Some("请先填写 WebDAV 服务器地址。".to_string());
            cx.notify();
            return;
        }
        let username = self
            .backup_ui
            .webdav_username_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let pw_raw = self
            .backup_ui
            .webdav_password_input
            .read(cx)
            .value()
            .to_string();
        let remote_path = self
            .backup_ui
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
            fallback_scope: Some(WebDavCredentialScope::Backup),
        };

        self.backup_ui.busy = true;
        self.backup_ui.error_message = None;
        self.backup_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.test_webdav_connection(req).await;
            let _ = this.update_in(cx, |view, _window, cx| {
                view.backup_ui.busy = false;
                match res {
                    Ok(resp) => {
                        let path_note = if resp.remote_path_exists {
                            "远端目录已就绪"
                        } else {
                            "远端目录将在首次备份时自动创建"
                        };
                        view.backup_ui.notice_message = Some(format!(
                            "WebDAV 连接成功（{} ms，{path_note}）",
                            resp.latency_ms
                        ));
                    }
                    Err(err) => {
                        view.backup_ui.error_message = Some(format!("WebDAV 测试连接失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._backup_task = Some(task);
    }

    pub(crate) fn trigger_backup_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let vault_id = vault.vault_id;
        let req = CreateBackupRequest {
            vault_id,
            target_kind: Some(self.backup_ui.draft_target),
            include_attachments: Some(self.backup_ui.draft_include_attachments),
            label: None,
            output_path: None,
        };

        self.backup_ui.busy = true;
        self.backup_ui.error_message = None;
        self.backup_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.create_backup_now(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.backup_ui.busy = false;
                match res {
                    Ok(resp) => {
                        let mut parts = Vec::new();
                        if let Some(loc) = &resp.local_backup {
                            parts.push(format!(
                                "本地 {}（{}）",
                                loc.file_name,
                                format_file_size(loc.archive_size_bytes)
                            ));
                        }
                        if let Some(dav) = &resp.webdav_backup {
                            parts.push(format!("已上传 WebDAV {}", dav.file_name));
                        }
                        if resp.pruned_local_count > 0 || resp.pruned_webdav_count > 0 {
                            parts.push(format!(
                                "已轮转清理旧备份 {} 份",
                                resp.pruned_local_count + resp.pruned_webdav_count
                            ));
                        }
                        view.backup_ui.notice_message = Some(format!(
                            "备份完成（{} ms）：{}",
                            resp.elapsed_ms,
                            parts.join(" · ")
                        ));
                        view.refresh_backup_panel(window, cx);
                    }
                    Err(err) => {
                        view.backup_ui.error_message = Some(format!("创建备份失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._backup_task = Some(task);
    }

    fn execute_delete_backup(
        &mut self,
        action: PendingBackupAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.backup_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let req = DeleteBackupRequest {
            vault_id: vault.vault_id,
            location: action.location,
            backup_id_or_name: action.backup_id,
        };
        self.backup_ui.busy = true;
        self.backup_ui.pending_delete = None;
        self.backup_ui.error_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.delete_backup(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.backup_ui.busy = false;
                match res {
                    Ok(resp) => {
                        view.backup_ui.notice_message = Some(format!(
                            "已删除{}备份：{}",
                            resp.location.label_zh(),
                            resp.file_name
                        ));
                        view.refresh_backup_panel(window, cx);
                    }
                    Err(err) => {
                        view.backup_ui.error_message = Some(format!("删除备份失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._backup_task = Some(task);
    }

    fn execute_restore_backup(
        &mut self,
        action: PendingBackupAction,
        mode: BackupRestoreMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.backup_ui.busy {
            return;
        }
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let target_root_path = if mode == BackupRestoreMode::NewVault {
            let dir = self
                .backup_ui
                .restore_target_dir_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            if dir.is_empty() {
                self.backup_ui.error_message =
                    Some("请先选择或输入恢复为新笔记库的目标空目录。".to_string());
                cx.notify();
                return;
            }
            Some(dir)
        } else {
            None
        };
        let new_vault_name = if mode == BackupRestoreMode::NewVault {
            let name = self
                .backup_ui
                .restore_new_name_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            (!name.is_empty()).then_some(name)
        } else {
            None
        };

        let req = RestoreBackupRequest {
            vault_id: Some(vault.vault_id),
            location: action.location,
            backup_path_or_name: if action.backup_id.starts_with("bk_") {
                action.backup_id
            } else {
                action.file_name
            },
            mode,
            target_root_path,
            new_vault_name,
        };

        self.backup_ui.busy = true;
        self.backup_ui.pending_restore_new_vault = None;
        self.backup_ui.pending_restore_overwrite = None;
        self.backup_ui.error_message = None;
        self.backup_ui.notice_message = None;
        let client = self.service_client.clone();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.restore_backup(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.backup_ui.busy = false;
                match res {
                    Ok(resp) => {
                        let safety_note = resp
                            .safety_backup
                            .as_ref()
                            .map(|s| format!("；已自动创建恢复前保护备份 {}", s.file_name))
                            .unwrap_or_default();
                        view.backup_ui.notice_message = Some(format!(
                            "恢复完成：{}（共恢复 {} 个文件，归档多余旧文件 {} 个{safety_note}）",
                            resp.vault_name, resp.restored_files, resp.archived_stale_files
                        ));
                        view.refresh_known_vaults(window, cx);
                        view.refresh_backup_panel(window, cx);
                        if mode == BackupRestoreMode::OverwriteExisting {
                            view.refresh_synced_content(window, cx);
                        }
                    }
                    Err(err) => {
                        view.backup_ui.error_message = Some(format!("恢复备份失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._backup_task = Some(task);
    }

    pub(crate) fn render_settings_backup(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sections: Vec<AnyElement> = Vec::new();

        if let Some(err) = &self.backup_ui.error_message {
            sections.push(
                banner(WeftleafIcon::TriangleAlert, err.clone(), p.status_err).into_any_element(),
            );
        }
        if let Some(notice) = &self.backup_ui.notice_message {
            sections.push(banner(WeftleafIcon::Check, notice.clone(), p.accent).into_any_element());
        }

        let Some(vault) = self.vault.as_ref() else {
            sections.push(
                settings_section_card(
                    "备份与恢复",
                    Some("未打开笔记库"),
                    p,
                    vec![
                        div()
                            .px(px(20.0))
                            .py(px(16.0))
                            .text_size(ui_rem(13.0))
                            .text_color(p.text_secondary)
                            .child("请先打开或创建一个笔记库，再配置本地或 WebDAV 备份策略。")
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

        sections.push(self.render_backup_policy_card(vault.display_name.as_str(), p, cx));
        sections.push(self.render_backup_webdav_card(p, cx));
        sections.push(self.render_backup_history_card(p, cx));

        div()
            .flex()
            .flex_col()
            .gap(px(22.0))
            .children(sections)
            .into_any_element()
    }

    fn render_backup_policy_card(
        &self,
        vault_name: &str,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.backup_ui.busy;
        let cfg = self.backup_ui.config.as_ref();
        let local_count = self
            .backup_ui
            .backups
            .as_ref()
            .map(|b| b.local_backups.len())
            .unwrap_or(0);
        let dav_count = self
            .backup_ui
            .backups
            .as_ref()
            .map(|b| b.webdav_backups.len())
            .unwrap_or(0);
        let last_backup_str = cfg
            .and_then(|c| c.last_backup_at_ms)
            .map(format_relative_time_zh)
            .unwrap_or_else(|| "尚未备份".to_string());
        let effective_dir = cfg
            .map(|c| c.effective_local_dir.clone())
            .unwrap_or_else(|| "默认配置目录".to_string());

        let status_color = if self.backup_ui.draft_enabled {
            p.status_ok
        } else {
            p.text_secondary
        };
        let status_label = if self.backup_ui.draft_enabled {
            "定时备份已启用"
        } else {
            "仅手动备份"
        };

        let hero_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .px(px(20.0))
            .py(px(16.0))
            .child(icon_tile(WeftleafIcon::Archive, status_color))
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
                            .child(status_pill(status_label, status_color)),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child(format!("上次备份：{last_backup_str}")),
                    ),
            )
            .child(
                Button::new("backup-now-btn")
                    .primary()
                    .small()
                    .disabled(busy)
                    .label(if busy { "处理中…" } else { "立即备份" })
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.trigger_backup_now(window, cx);
                    })),
            );

        let stats_row = div()
            .flex()
            .flex_row()
            .gap(px(10.0))
            .px(px(20.0))
            .pb(px(14.0))
            .child(stat_tile("本地备份", format!("{local_count} 份"), None, p))
            .child(stat_tile(
                "WebDAV 备份",
                format!("{dav_count} 份"),
                if dav_count > 0 { Some(p.accent) } else { None },
                p,
            ))
            .child(stat_tile(
                "最大保留份数",
                format!(
                    "{} 份",
                    cfg.map(|c| c.max_retention)
                        .unwrap_or(BACKUP_MAX_RETENTION_DEFAULT)
                ),
                None,
                p,
            ));

        let target_idx = match self.backup_ui.draft_target {
            BackupTargetKind::Local => 0,
            BackupTargetKind::WebDav => 1,
            BackupTargetKind::LocalAndWebDav => 2,
        };
        let target_selector = Segmented::new("backup-target-mode", p)
            .compact()
            .item(
                "仅本地目录",
                cx.listener(|view, _, _, cx| {
                    view.backup_ui.draft_target = BackupTargetKind::Local;
                    cx.notify();
                }),
            )
            .item(
                "仅 WebDAV",
                cx.listener(|view, _, _, cx| {
                    view.backup_ui.draft_target = BackupTargetKind::WebDav;
                    cx.notify();
                }),
            )
            .item(
                "本地 + WebDAV",
                cx.listener(|view, _, _, cx| {
                    view.backup_ui.draft_target = BackupTargetKind::LocalAndWebDav;
                    cx.notify();
                }),
            )
            .selected(Some(target_idx));

        let form_body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child("启用定时自动备份"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("后台服务按设定周期自动打包 ZIP64 归档并清理超出保留份数的最旧备份"),
                            ),
                    )
                    .child(
                        Switch::new("backup-auto-enabled-switch")
                            .checked(self.backup_ui.draft_enabled)
                            .on_click(cx.listener(|view, checked, _, cx| {
                                view.backup_ui.draft_enabled = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(ui_rem(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("备份目标"),
                    )
                    .child(target_selector),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child("包含图片与非 Markdown 附件"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("关闭后仅备份 Markdown 笔记与 Canvas 白板，可显著减小备份体积"),
                            ),
                    )
                    .child(
                        Switch::new("backup-include-attachments-switch")
                            .checked(self.backup_ui.draft_include_attachments)
                            .on_click(cx.listener(|view, checked, _, cx| {
                                view.backup_ui.draft_include_attachments = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(
                        div().flex_1().child(form_field(
                            "定时周期（分钟）",
                            "最小 15 分钟，默认 1440（24 小时）",
                            Input::new(&self.backup_ui.interval_minutes_input).small(),
                            p,
                        )),
                    )
                    .child(
                        div().flex_1().child(form_field(
                            "最大保留份数",
                            "超出后自动删除最旧备份（范围 1–200）",
                            Input::new(&self.backup_ui.max_retention_input).small(),
                            p,
                        )),
                    ),
            )
            .child(form_field(
                "本地备份目录",
                format!("当前生效目录：{effective_dir}"),
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.backup_ui.local_dir_input).small()),
                    )
                    .child(
                        Button::new("backup-pick-dir-btn")
                            .outline()
                            .small()
                            .label("选择目录")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.pick_backup_local_dir(window, cx);
                            })),
                    ),
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .pt(px(4.0))
                    .child(
                        Button::new("backup-save-config-btn")
                            .primary()
                            .small()
                            .disabled(busy)
                            .label("保存策略")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.save_backup_config(window, cx);
                            })),
                    ),
            );

        settings_section_card(
            "自动备份与保留策略",
            Some("标准 UTF-8 ZIP64"),
            p,
            vec![
                div()
                    .flex()
                    .flex_col()
                    .child(hero_row)
                    .child(stats_row)
                    .into_any_element(),
                form_body.into_any_element(),
            ],
        )
        .into_any_element()
    }

    fn render_backup_webdav_card(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.backup_ui.busy;
        let has_saved_pw = self
            .backup_ui
            .config
            .as_ref()
            .is_some_and(|c| c.has_webdav_password);
        let can_copy_sync_dav = self
            .sync_ui
            .webdav_status
            .as_ref()
            .is_some_and(|st| st.bound && st.server_url.is_some());

        let body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(16.0))
            .child(
                div()
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("当备份目标选择「仅 WebDAV」或「本地 + WebDAV」时，备份包将流式上传至以下 WebDAV 目录；密码独立存放于本机配置目录，绝不写入笔记库。"),
            )
            .child(form_field(
                "WebDAV 服务器地址",
                "",
                Input::new(&self.backup_ui.webdav_url_input).small(),
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(
                        div().flex_1().child(form_field(
                            "用户名",
                            "",
                            Input::new(&self.backup_ui.webdav_username_input).small(),
                            p,
                        )),
                    )
                    .child(
                        div().flex_1().child(form_field(
                            "应用密码",
                            if has_saved_pw {
                                "已保存密码，留空将沿用现有密码"
                            } else {
                                ""
                            },
                            Input::new(&self.backup_ui.webdav_password_input).small(),
                            p,
                        )),
                    ),
            )
            .child(form_field(
                "远端备份子目录",
                "例如 Weftleaf/Backups（首次上传自动创建）",
                Input::new(&self.backup_ui.webdav_remote_path_input).small(),
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .pt(px(4.0))
                    .child(div().when(can_copy_sync_dav, |el| {
                        el.child(
                            Button::new("backup-copy-webdav-sync-btn")
                                .ghost()
                                .small()
                                .label("填入 WebDAV 同步地址与账号")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if let Some(st) = view.sync_ui.webdav_status.clone() {
                                        if let Some(url) = st.server_url {
                                            view.backup_ui.webdav_url_input.update(
                                                cx,
                                                |input, cx| input.set_value(url, window, cx),
                                            );
                                        }
                                        if let Some(user) = st.username {
                                            view.backup_ui.webdav_username_input.update(
                                                cx,
                                                |input, cx| input.set_value(user, window, cx),
                                            );
                                        }
                                        view.backup_ui.notice_message = Some(
                                            "已填入 WebDAV 地址与账号，请填写应用密码后保存策略。"
                                                .to_string(),
                                        );
                                        cx.notify();
                                    }
                                })),
                        )
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("backup-test-webdav-btn")
                                    .outline()
                                    .small()
                                    .disabled(busy)
                                    .label("测试连接")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.test_backup_webdav_connection(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("backup-save-webdav-btn")
                                    .primary()
                                    .small()
                                    .disabled(busy)
                                    .label("保存 WebDAV 备份配置")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save_backup_config(window, cx);
                                    })),
                            ),
                    ),
            );

        settings_section_card(
            "WebDAV 备份目标",
            if has_saved_pw {
                Some("已配置凭据")
            } else {
                Some("可选")
            },
            p,
            vec![body.into_any_element()],
        )
        .into_any_element()
    }

    fn render_backup_history_card(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.backup_ui.busy;
        let loading = self.backup_ui.loading;
        let mut rows: Vec<AnyElement> = Vec::new();

        // Top toolbar row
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
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child("支持恢复为独立新库，或覆盖当前库（覆盖前将强制先创建本地保护备份，并将多余旧文件移入 .weftleaf/trash/）。"),
                )
                .child(
                    Button::new("backup-refresh-list-btn")
                        .outline()
                        .small()
                        .disabled(loading || busy)
                        .label(if loading { "刷新中…" } else { "刷新列表" })
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.refresh_backup_panel(window, cx);
                        })),
                )
                .into_any_element(),
        );

        if let Some(list) = &self.backup_ui.backups {
            if let Some(dav_err) = &list.webdav_error {
                rows.push(
                    div()
                        .px(px(20.0))
                        .py(px(10.0))
                        .child(banner(
                            WeftleafIcon::TriangleAlert,
                            format!("WebDAV 远端备份暂不可达（仍可正常管理本地备份）：{dav_err}"),
                            p.status_warn,
                        ))
                        .into_any_element(),
                );
            }

            let mut combined: Vec<&BackupRecord> = Vec::new();
            combined.extend(list.local_backups.iter());
            combined.extend(list.webdav_backups.iter());

            if combined.is_empty() {
                rows.push(
                    empty_state(
                        WeftleafIcon::Archive,
                        p.text_secondary,
                        "暂无备份记录",
                        "点击上方「立即备份」即可为当前笔记库生成标准 ZIP64 备份包。",
                        p,
                    )
                    .into_any_element(),
                );
            } else {
                for (idx, rec) in combined.into_iter().enumerate() {
                    rows.push(self.render_single_backup_row(idx, rec, p, cx));
                }
            }
        } else {
            rows.push(
                div()
                    .px(px(20.0))
                    .py(px(16.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child(if loading {
                        "正在加载备份历史…"
                    } else {
                        "尚未加载备份历史。"
                    })
                    .into_any_element(),
            );
        }

        settings_section_card("备份历史与安全恢复", Some("本地与 WebDAV 备份包"), p, rows)
            .into_any_element()
    }

    fn render_single_backup_row(
        &self,
        idx: usize,
        rec: &BackupRecord,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.backup_ui.busy;
        let action = PendingBackupAction {
            location: rec.location,
            backup_id: rec.backup_id.clone(),
            file_name: rec.file_name.clone(),
        };

        let is_new_vault_open = self.backup_ui.pending_restore_new_vault.as_ref() == Some(&action);
        let is_overwrite_open = self.backup_ui.pending_restore_overwrite.as_ref() == Some(&action);
        let is_delete_open = self.backup_ui.pending_delete.as_ref() == Some(&action);

        let loc_bg = if rec.location == BackupLocation::WebDav {
            p.accent_soft
        } else {
            p.surface
        };
        let loc_fg = if rec.location == BackupLocation::WebDav {
            p.accent
        } else {
            p.text_secondary
        };

        let trigger_color = match rec.trigger {
            BackupTriggerKind::Manual => p.text_secondary,
            BackupTriggerKind::Scheduled => p.status_ok,
            BackupTriggerKind::PreRestore => p.status_warn,
        };

        let time_str = if rec.created_at_ms > 0 {
            format_relative_time_zh(rec.created_at_ms)
        } else {
            "远端文件".to_string()
        };
        let meta_line = if rec.file_count > 0 {
            format!(
                "{} · {} 个文件 · {}",
                format_file_size(rec.archive_size_bytes),
                rec.file_count,
                time_str
            )
        } else {
            format!(
                "{} · {}",
                format_file_size(rec.archive_size_bytes),
                time_str
            )
        };

        let act_new = action.clone();
        let act_over = action.clone();
        let act_del = action.clone();
        let act_exec_new = action.clone();
        let act_exec_over = action.clone();
        let act_exec_del = action.clone();

        div()
            .id(ElementId::Name(SharedString::from(format!(
                "backup-row-{idx}-{}",
                rec.backup_id
            ))))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(20.0))
            .py(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(sized_icon(WeftleafIcon::FileArchive, icon_size::INLINE).text_color(loc_fg))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ui_rem(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(rec.file_name.clone()),
                                    )
                                    .child(pill_badge(rec.location.label_zh(), loc_bg, loc_fg))
                                    .child(status_pill(rec.trigger.label_zh(), trigger_color)),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child(meta_line),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Button::new(ElementId::Name(SharedString::from(format!(
                                    "backup-restore-new-{idx}"
                                ))))
                                .outline()
                                .xsmall()
                                .disabled(busy)
                                .label("恢复为新库")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.backup_ui.pending_restore_overwrite = None;
                                    view.backup_ui.pending_delete = None;
                                    view.backup_ui.pending_restore_new_vault =
                                        if view.backup_ui.pending_restore_new_vault.as_ref()
                                            == Some(&act_new)
                                        {
                                            None
                                        } else {
                                            Some(act_new.clone())
                                        };
                                    cx.notify();
                                })),
                            )
                            .child(
                                Button::new(ElementId::Name(SharedString::from(format!(
                                    "backup-restore-over-{idx}"
                                ))))
                                .outline()
                                .xsmall()
                                .disabled(busy)
                                .label("覆盖恢复")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.backup_ui.pending_restore_new_vault = None;
                                    view.backup_ui.pending_delete = None;
                                    view.backup_ui.pending_restore_overwrite =
                                        if view.backup_ui.pending_restore_overwrite.as_ref()
                                            == Some(&act_over)
                                        {
                                            None
                                        } else {
                                            Some(act_over.clone())
                                        };
                                    cx.notify();
                                })),
                            )
                            .child(
                                Button::new(ElementId::Name(SharedString::from(format!(
                                    "backup-delete-{idx}"
                                ))))
                                .ghost()
                                .xsmall()
                                .disabled(busy)
                                .label("删除")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.backup_ui.pending_restore_new_vault = None;
                                    view.backup_ui.pending_restore_overwrite = None;
                                    view.backup_ui.pending_delete =
                                        if view.backup_ui.pending_delete.as_ref() == Some(&act_del)
                                        {
                                            None
                                        } else {
                                            Some(act_del.clone())
                                        };
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            .when(is_new_vault_open, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .p(px(12.0))
                        .rounded(radius::MD)
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.border_subtle)
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child("恢复为独立新笔记库（不影响当前库）"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div().flex_1().child(
                                        Input::new(&self.backup_ui.restore_target_dir_input)
                                            .small(),
                                    ),
                                )
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-pick-restore-dir-{idx}"
                                    ))))
                                    .outline()
                                    .small()
                                    .label("选择空目录")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.pick_restore_target_dir(window, cx);
                                    })),
                                ),
                        )
                        .child(Input::new(&self.backup_ui.restore_new_name_input).small())
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-cancel-new-{idx}"
                                    ))))
                                    .ghost()
                                    .small()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.backup_ui.pending_restore_new_vault = None;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-confirm-new-{idx}"
                                    ))))
                                    .primary()
                                    .small()
                                    .disabled(busy)
                                    .label("确认恢复为新库")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.execute_restore_backup(
                                            act_exec_new.clone(),
                                            BackupRestoreMode::NewVault,
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        ),
                )
            })
            .when(is_overwrite_open, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .p(px(12.0))
                        .rounded(radius::MD)
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn_border)
                        .child(
                            div()
                                .flex_1()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_primary)
                                .child("确认覆盖恢复当前笔记库？系统会先自动创建一份本地保护备份，并将当前库中多余旧文件移入 .weftleaf/trash/。"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-cancel-over-{idx}"
                                    ))))
                                    .ghost()
                                    .small()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.backup_ui.pending_restore_overwrite = None;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-confirm-over-{idx}"
                                    ))))
                                    .danger()
                                    .small()
                                    .disabled(busy)
                                    .label("确认覆盖恢复")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.execute_restore_backup(
                                            act_exec_over.clone(),
                                            BackupRestoreMode::OverwriteExisting,
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        ),
                )
            })
            .when(is_delete_open, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .p(px(10.0))
                        .rounded(radius::MD)
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.status_err.opacity(0.4))
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_primary)
                                .child(format!(
                                    "确认永久删除此{}备份文件？此操作不影响当前笔记库正文。",
                                    rec.location.label_zh()
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-cancel-del-{idx}"
                                    ))))
                                    .ghost()
                                    .small()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.backup_ui.pending_delete = None;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "backup-confirm-del-{idx}"
                                    ))))
                                    .danger()
                                    .small()
                                    .disabled(busy)
                                    .label("确认删除")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.execute_delete_backup(
                                            act_exec_del.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        ),
                )
            })
            .into_any_element()
    }
}
