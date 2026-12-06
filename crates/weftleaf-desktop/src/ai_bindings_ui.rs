//! Desktop AI & Memory Binding Management UI (S4 / Phase 2).
//!
//! Rendered inside Settings → **AI 与记忆** (`SettingsSection::AiAndMemory`),
//! also reachable from the Command Palette and the Memory Governance Bar.
//!
//! Capabilities:
//! - Register and inspect Projects (code root + dedicated project memory vault + optional read-only global memory vault).
//! - Create, toggle permissions on, and immediately revoke AI Client Bindings.
//!   Newly issued tokens are written strictly to the current user's local profile store
//!   (`<profile_dir>/bindings/<binding_id>.token`) and NEVER embedded in copied configs.
//! - One-click copy for Codex `config.toml` snippet, `codex mcp add` command, generic stdio
//!   `mcpServers` JSON, and a thin copy-only `AGENTS.md` / `CLAUDE.md` guidance block.
//! - Live structured read/write audit trail (`memory_audit_log`) for observability.

use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use weftleaf_core::{
    ALL_MEMORY_TOOLS, BindingId, BindingStatus, ClientBindingSummary, CreateClientBindingRequest,
    CreateProjectRequest, DEFAULT_READ_ONLY_MEMORY_TOOLS, EnsureManagedMemoryVaultRequest,
    MemoryAuditEntry, MemoryScope, ProjectId, ProjectSummary, UpdateClientBindingRequest, VaultId,
    VaultKind, VaultSummary, format_codex_mcp_add_command, format_codex_mcp_toml_snippet,
    format_generic_mcp_json_snippet, format_thin_agents_md_snippet,
};
use weftleaf_protocol::ProfilePaths;

use crate::icons::{WeftleafIcon, labeled_icon_button};
use crate::settings_panel::{pill_badge, settings_section_card};
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::view_models::{ActiveOverlay, SettingsSection};
use crate::views::WeftleafApp;

/// UI state owned by [`WeftleafApp`] for the Settings → AI 与记忆 panel.
pub struct AiBindingsState {
    pub projects: Vec<ProjectSummary>,
    pub bindings: Vec<ClientBindingSummary>,
    pub audit_entries: Vec<MemoryAuditEntry>,
    pub loading: bool,
    pub busy: bool,
    pub error_message: Option<String>,
    pub copied_notice: Option<String>,
    pub project_name_input: Entity<InputState>,
    pub project_code_root_input: Entity<InputState>,
    pub auto_create_project_vault: bool,
    pub auto_create_global_vault: bool,
    pub selected_project_vault_id: Option<VaultId>,
    pub selected_global_vault_id: Option<VaultId>,
    pub selected_binding_project_id: Option<ProjectId>,
    pub binding_name_input: Entity<InputState>,
    pub allow_project_write: bool,
    pub allow_global_read: bool,
}

impl AiBindingsState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let project_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如：Weftleaf"));
        let project_code_root_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("代码仓库根目录绝对路径，可点击右侧浏览…")
        });
        let binding_name_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("客户端名称，例如 Codex");
            input.set_value("Codex", window, cx);
            input
        });

        Self {
            projects: Vec::new(),
            bindings: Vec::new(),
            audit_entries: Vec::new(),
            loading: false,
            busy: false,
            error_message: None,
            copied_notice: None,
            project_name_input,
            project_code_root_input,
            auto_create_project_vault: true,
            auto_create_global_vault: true,
            selected_project_vault_id: None,
            selected_global_vault_id: None,
            selected_binding_project_id: None,
            binding_name_input,
            // ADR-007: autonomous project writes default to OFF until explicitly opted in.
            allow_project_write: false,
            allow_global_read: true,
        }
    }

    /// Reconciles selected vault/project defaults against currently loaded lists.
    pub fn sync_defaults(&mut self, known_vaults: &[VaultSummary]) {
        let proj_vaults: Vec<VaultId> = known_vaults
            .iter()
            .filter(|v| {
                v.available
                    && v.kind == VaultKind::Memory
                    && v.memory_scope == Some(MemoryScope::Project)
            })
            .map(|v| v.vault_id)
            .collect();
        if self
            .selected_project_vault_id
            .is_none_or(|id| !proj_vaults.contains(&id))
        {
            self.selected_project_vault_id = proj_vaults.first().copied();
        }

        let global_vaults: Vec<VaultId> = known_vaults
            .iter()
            .filter(|v| {
                v.available
                    && v.kind == VaultKind::Memory
                    && v.memory_scope == Some(MemoryScope::Global)
            })
            .map(|v| v.vault_id)
            .collect();
        if let Some(gid) = self.selected_global_vault_id
            && !global_vaults.contains(&gid)
        {
            self.selected_global_vault_id = None;
        }
        if self.auto_create_global_vault
            && self.selected_global_vault_id.is_none()
            && let Some(first_global) = global_vaults.first().copied()
        {
            self.selected_global_vault_id = Some(first_global);
        }

        if self
            .selected_binding_project_id
            .is_none_or(|pid| !self.projects.iter().any(|p| p.project_id == pid))
        {
            self.selected_binding_project_id = self.projects.first().map(|p| p.project_id);
        }
    }
}

/// Resolves `weftleaf-cli.exe` adjacent to the currently running `weftleaf.exe`.
pub fn resolve_sibling_cli_path(current_exe: Option<&Path>) -> String {
    let bin_name = if cfg!(windows) {
        "weftleaf-cli.exe"
    } else {
        "weftleaf-cli"
    };
    if let Some(dir) = current_exe.and_then(|p| p.parent()) {
        let candidate = dir.join(bin_name);
        return candidate.to_string_lossy().into_owned();
    }
    bin_name.to_string()
}

/// Returns `Some(profile_dir)` only when running under a non-default `--profile-dir`.
pub fn detect_custom_profile_arg(
    active_profile_dir: &Path,
    default_profile_dir: Option<&Path>,
) -> Option<String> {
    let same_as_default = default_profile_dir.is_some_and(|def| {
        if cfg!(windows) {
            def.to_string_lossy()
                .eq_ignore_ascii_case(&active_profile_dir.to_string_lossy())
        } else {
            def == active_profile_dir
        }
    });
    if same_as_default {
        None
    } else {
        Some(active_profile_dir.to_string_lossy().into_owned())
    }
}

pub fn effective_allowed_tools_for_toggle(allow_project_write: bool) -> Vec<String> {
    let slice = if allow_project_write {
        ALL_MEMORY_TOOLS
    } else {
        DEFAULT_READ_ONLY_MEMORY_TOOLS
    };
    slice.iter().map(|s| (*s).to_string()).collect()
}

pub fn format_audit_outcome_label(outcome: &str) -> &'static str {
    match outcome {
        "ok" | "success" => "成功",
        "complete" => "完整",
        "incomplete" => "不完整",
        "denied" | "permission_denied" => "已拒绝",
        "stale" | "stale_revision" => "版本过期",
        "conflict" => "冲突",
        "rate_limited" => "限流",
        "error" => "失败",
        _ => "记录",
    }
}

impl WeftleafApp {
    pub(crate) fn open_settings_ai_bindings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vault_switcher_open = false;
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.settings_reset_confirm = false;
        self.settings_section = SettingsSection::AiAndMemory;
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.refresh_known_vaults(window, cx);
        self.refresh_ai_bindings_data(cx);
        cx.notify();
    }

    pub(crate) fn refresh_ai_bindings_data(&mut self, cx: &mut Context<Self>) {
        self.latest_ai_bindings_seq = self.latest_ai_bindings_seq.saturating_add(1);
        let seq = self.latest_ai_bindings_seq;
        self.ai_bindings.loading = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let projects_res = client.list_projects().await;
            let bindings_res = client.list_client_bindings(None).await;
            let audit_res = client.list_memory_audit_log(None, 20).await;

            let _ = this.update(cx, |view, cx| {
                if view.latest_ai_bindings_seq != seq {
                    return;
                }
                view.ai_bindings.loading = false;
                match (projects_res, bindings_res) {
                    (Ok(projects), Ok(bindings)) => {
                        view.ai_bindings.projects = projects;
                        view.ai_bindings.bindings = bindings;
                        if let Ok(audit) = audit_res {
                            view.ai_bindings.audit_entries = audit;
                        }
                        view.ai_bindings.sync_defaults(&view.known_vaults);
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        view.ai_bindings.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    pub(crate) fn prompt_project_code_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择项目代码根目录".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let inferred_name = dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string);
                let _ = this.update_in(cx, |view, window, cx| {
                    view.ai_bindings
                        .project_code_root_input
                        .update(cx, |input, cx| {
                            input.set_value(dir_str, window, cx);
                        });
                    let name_empty = view
                        .ai_bindings
                        .project_name_input
                        .read(cx)
                        .value()
                        .trim()
                        .is_empty();
                    if name_empty && let Some(name) = inferred_name {
                        view.ai_bindings.project_name_input.update(cx, |input, cx| {
                            input.set_value(name, window, cx);
                        });
                    }
                    cx.notify();
                });
            }
        });
        self._picker_task = Some(task);
    }

    pub(crate) fn prompt_managed_memory_root_dir(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择统一 AI 记忆库存储根目录".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |view, _window, cx| {
                    view.apply_managed_memory_root_dir(Some(dir_str), cx);
                });
            }
        });
        self._picker_task = Some(task);
    }

    pub(crate) fn apply_managed_memory_root_dir(
        &mut self,
        next_root: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.ai_bindings.busy {
            return;
        }
        let mut candidate = self.user_config.clone();
        candidate.memory_root_dir = next_root.clone();
        candidate.sanitize();
        let normalized_next = candidate.memory_root_dir.clone();

        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = client.save_user_config(candidate).await;
            let _ = this.update(cx, |view, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(()) => {
                        view.user_config.memory_root_dir = normalized_next.clone();
                        view.ai_bindings.copied_notice = Some(match normalized_next {
                            Some(path) => format!("已更新统一记忆库根目录：{path}"),
                            None => "已恢复默认统一记忆库根目录（Profile/memories）".to_string(),
                        });
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    pub(crate) fn init_managed_global_memory_from_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ai_bindings.busy {
            return;
        }
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
                    scope: MemoryScope::Global,
                    name: None,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(vault) => {
                        view.ai_bindings.selected_global_vault_id = Some(vault.vault_id);
                        view.ai_bindings.auto_create_global_vault = true;
                        view.ai_bindings.copied_notice =
                            Some(format!("统一托管全局记忆库已就绪：{}", vault.root_path));
                        view.refresh_known_vaults(window, cx);
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    pub(crate) fn submit_create_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_bindings.busy {
            return;
        }
        let name = self
            .ai_bindings
            .project_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let code_root_path = self
            .ai_bindings
            .project_code_root_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() || code_root_path.is_empty() {
            self.ai_bindings.error_message = Some("请填写项目名称和代码根目录路径。".to_string());
            cx.notify();
            return;
        }

        let auto_create_project = self.ai_bindings.auto_create_project_vault
            || self.ai_bindings.selected_project_vault_id.is_none();
        let explicit_project_vault_id = self.ai_bindings.selected_project_vault_id;
        let auto_create_global = self.ai_bindings.auto_create_global_vault;
        let explicit_global_vault_id = self.ai_bindings.selected_global_vault_id;

        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let pmv_res = if auto_create_project {
                client
                    .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
                        scope: MemoryScope::Project,
                        name: Some(name.clone()),
                    })
                    .await
                    .map(|v| (v.vault_id, true))
            } else if let Some(vid) = explicit_project_vault_id {
                Ok((vid, false))
            } else {
                client
                    .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
                        scope: MemoryScope::Project,
                        name: Some(name.clone()),
                    })
                    .await
                    .map(|v| (v.vault_id, true))
            };

            let res = match pmv_res {
                Ok((project_memory_vault_id, created_project_vault)) => {
                    let gmv_res = match explicit_global_vault_id {
                        Some(gid) => Ok(Some(gid)),
                        None if auto_create_global => client
                            .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
                                scope: MemoryScope::Global,
                                name: None,
                            })
                            .await
                            .map(|v| Some(v.vault_id)),
                        None => Ok(None),
                    };
                    match gmv_res {
                        Ok(global_memory_vault_id) => client
                            .create_project(CreateProjectRequest {
                                name,
                                code_root_path,
                                project_memory_vault_id,
                                global_memory_vault_id,
                            })
                            .await
                            .map(|project| (project, created_project_vault)),
                        Err(err) => Err(err),
                    }
                }
                Err(err) => Err(err),
            };

            let _ = this.update_in(cx, |view, window, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok((project, created_project_vault)) => {
                        view.ai_bindings.selected_binding_project_id = Some(project.project_id);
                        view.ai_bindings
                            .project_name_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        view.ai_bindings
                            .project_code_root_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        view.info_notice = Some(if created_project_vault {
                            format!(
                                "已创建记忆项目「{}」并自动初始化托管项目记忆库",
                                project.name
                            )
                        } else {
                            format!("已创建记忆项目「{}」", project.name)
                        });
                        view.refresh_known_vaults(window, cx);
                        view.refresh_ai_bindings_data(cx);
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    pub(crate) fn submit_create_client_binding(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ai_bindings.busy {
            return;
        }
        let Some(project_id) = self.ai_bindings.selected_binding_project_id else {
            self.ai_bindings.error_message = Some("请先创建并选择要绑定的项目。".to_string());
            cx.notify();
            return;
        };
        let display_name = self
            .ai_bindings
            .binding_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if display_name.is_empty() {
            self.ai_bindings.error_message =
                Some("请填写客户端绑定名称（例如 Codex）。".to_string());
            cx.notify();
            return;
        }

        let allow_project_write = self.ai_bindings.allow_project_write;
        let allow_global_read = self.ai_bindings.allow_global_read;
        let profile_dir = self.service_client.profile_dir();
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_client_binding(CreateClientBindingRequest {
                    project_id,
                    display_name,
                    allow_project_write,
                    allow_global_read,
                    allowed_tools: effective_allowed_tools_for_toggle(allow_project_write),
                    max_output_bytes: None,
                })
                .await;

            let _ = this.update_in(cx, |view, _window, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(created) => {
                        match ProfilePaths::resolve(Some(&profile_dir)).and_then(|paths| {
                            paths.save_binding_token(
                                created.binding.binding_id,
                                &created.binding_token,
                            )
                        }) {
                            Ok(_) => {
                                view.ai_bindings.copied_notice = Some(format!(
                                    "已创建绑定「{}」，凭据已安全保存至本地 profile 目录（复制的配置不含明文凭据）",
                                    created.binding.display_name
                                ));
                                view.info_notice = Some(format!(
                                    "已创建客户端绑定「{}」",
                                    created.binding.display_name
                                ));
                            }
                            Err(err) => {
                                view.ai_bindings.error_message = Some(format!(
                                    "绑定已在服务端创建，但本地保存凭据文件失败：{err}"
                                ));
                            }
                        }
                        view.refresh_ai_bindings_data(cx);
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    pub(crate) fn update_binding_permissions(
        &mut self,
        binding_id: BindingId,
        allow_project_write: Option<bool>,
        allow_global_read: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.ai_bindings.busy {
            return;
        }
        let allowed_tools = allow_project_write.map(effective_allowed_tools_for_toggle);
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let res = client
                .update_client_binding(UpdateClientBindingRequest {
                    binding_id,
                    display_name: None,
                    allow_project_write,
                    allow_global_read,
                    allowed_tools,
                    max_output_bytes: None,
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(_) => view.refresh_ai_bindings_data(cx),
                    Err(err) => view.ai_bindings.error_message = Some(err.to_string()),
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    pub(crate) fn revoke_binding_from_ui(&mut self, binding_id: BindingId, cx: &mut Context<Self>) {
        if self.ai_bindings.busy {
            return;
        }
        let profile_dir = self.service_client.profile_dir();
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let res = client.revoke_client_binding(binding_id).await;
            let _ = this.update(cx, |view, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(revoked) => {
                        if let Ok(paths) = ProfilePaths::resolve(Some(&profile_dir)) {
                            paths.remove_binding_token(revoked.binding_id);
                        }
                        view.ai_bindings.copied_notice = Some(format!(
                            "已立即撤销绑定「{}」，已连接的 MCP 管道将在下次请求即刻失效",
                            revoked.display_name
                        ));
                        view.refresh_ai_bindings_data(cx);
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    fn current_cli_and_profile_for_snippets(&self) -> (String, Option<String>) {
        let current_exe = std::env::current_exe().ok();
        let cli_path = resolve_sibling_cli_path(current_exe.as_deref());
        let active_profile = self.service_client.profile_dir();
        let default_profile = ProfilePaths::resolve(None).ok().map(|p| p.profile_dir);
        let custom_profile = detect_custom_profile_arg(&active_profile, default_profile.as_deref());
        (cli_path, custom_profile)
    }

    fn copy_ai_snippet(&mut self, content: String, label: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(content));
        self.ai_bindings.copied_notice = Some(format!("已复制：{label}（绝不自动修改外部文件）"));
        self.info_notice = Some(format!("已复制 {label}"));
        cx.notify();
    }

    /// Renders the Settings → **AI 与记忆** content pane.
    pub(crate) fn render_settings_ai_and_memory(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let project_mem_vaults: Vec<&VaultSummary> = self
            .known_vaults
            .iter()
            .filter(|v| {
                v.available
                    && v.kind == VaultKind::Memory
                    && v.memory_scope == Some(MemoryScope::Project)
            })
            .collect();
        let global_mem_vaults: Vec<&VaultSummary> = self
            .known_vaults
            .iter()
            .filter(|v| {
                v.available
                    && v.kind == VaultKind::Memory
                    && v.memory_scope == Some(MemoryScope::Global)
            })
            .collect();

        let mut root = div().flex().flex_col().gap(px(20.0));

        // Transparency & feedback banner (spec section 17.3)
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .px(px(16.0))
                .py(px(12.0))
                .rounded(radius::MD)
                .bg(p.accent_soft)
                .border_1()
                .border_color(p.accent.opacity(0.32))
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("授权边界与数据透明声明"),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child("AI 客户端仅能通过受限 MCP 管道访问已绑定的项目记忆库与可选只读全局记忆库，普通笔记库默认完全隔离。复制的配置片段绝不含明文凭据，笺织也绝不自动改写外部客户端配置或 AGENTS.md。"),
                ),
        );

        if let Some(err) = &self.ai_bindings.error_message {
            root = root.child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(radius::MD)
                    .bg(p.status_err_bg)
                    .border_1()
                    .border_color(p.status_err.opacity(0.4))
                    .text_size(ui_rem(12.0))
                    .text_color(p.status_err)
                    .child(err.clone()),
            );
        }

        if let Some(notice) = &self.ai_bindings.copied_notice {
            root = root.child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(radius::MD)
                    .bg(p.status_ok.opacity(0.12))
                    .border_1()
                    .border_color(p.status_ok.opacity(0.35))
                    .text_size(ui_rem(12.0))
                    .text_color(p.status_ok)
                    .child(notice.clone()),
            );
        }

        // ── Card 0: Unified Managed Memory Root ──────────────────────────────
        let managed_root = self.effective_managed_memory_root();
        let managed_root_str = managed_root.to_string_lossy().into_owned();
        let is_custom_root = self.user_config.memory_root_dir.is_some();
        let managed_root_exists = managed_root.exists();
        let has_global_vault = !global_mem_vaults.is_empty();
        let reveal_root = managed_root.clone();

        let mut storage_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        if !has_global_vault {
            storage_actions = storage_actions.child(
                Button::new("init-managed-global-mem-btn")
                    .xsmall()
                    .primary()
                    .disabled(self.ai_bindings.busy)
                    .label("初始化全局记忆库")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.init_managed_global_memory_from_settings(window, cx);
                    })),
            );
        }
        if managed_root_exists {
            storage_actions = storage_actions.child(
                labeled_icon_button(
                    "reveal-managed-mem-root-btn",
                    WeftleafIcon::FolderSearch,
                    "打开目录",
                    14.0,
                    false,
                )
                .xsmall()
                .ghost()
                .on_click(move |_, _, cx| {
                    cx.reveal_path(&reveal_root);
                }),
            );
        }
        storage_actions = storage_actions.child(
            labeled_icon_button(
                "change-managed-mem-root-btn",
                WeftleafIcon::FolderOpen,
                "更改目录",
                14.0,
                false,
            )
            .xsmall()
            .outline()
            .disabled(self.ai_bindings.busy)
            .on_click(cx.listener(|view, _, window, cx| {
                view.prompt_managed_memory_root_dir(window, cx);
            })),
        );
        if is_custom_root {
            storage_actions = storage_actions.child(
                Button::new("reset-managed-mem-root-btn")
                    .xsmall()
                    .ghost()
                    .disabled(self.ai_bindings.busy)
                    .label("恢复默认")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.apply_managed_memory_root_dir(None, cx);
                    })),
            );
        }

        let managed_storage_row = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui_rem(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(managed_root_str),
                            )
                            .child(if is_custom_root {
                                pill_badge("自定义路径", p.accent_soft, p.accent)
                            } else {
                                pill_badge("默认托管", p.hover_bg, p.text_secondary)
                            }),
                    )
                    .child(storage_actions),
            )
            .child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child("全局记忆库自动维护在 global/，各项目专属记忆库自动创建于 projects/<项目名>/；更改路径仅影响后续新建的托管记忆库，不会移动或删除已有文件。"),
            )
            .into_any_element();

        root = root.child(settings_section_card(
            "统一记忆库存储位置",
            Some("点击记忆库域或绑定项目时自动在此目录下创建并维护 AI 记忆库"),
            p,
            vec![managed_storage_row],
        ));

        // ── Card 1: Projects ─────────────────────────────────────────────────
        let mut project_rows: Vec<AnyElement> = Vec::new();

        if self.ai_bindings.projects.is_empty() {
            project_rows.push(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child(if self.ai_bindings.loading {
                        "正在加载已注册项目…"
                    } else {
                        "尚未绑定代码项目。可在下方将代码根目录关联到专属「项目记忆库」。"
                    })
                    .into_any_element(),
            );
        } else {
            for (idx, proj) in self.ai_bindings.projects.iter().enumerate() {
                let pm_name = self
                    .known_vaults
                    .iter()
                    .find(|v| v.vault_id == proj.project_memory_vault_id)
                    .map(|v| v.display_name.clone())
                    .unwrap_or_else(|| proj.project_memory_vault_id.to_string());
                let gm_name = proj.global_memory_vault_id.map(|gid| {
                    self.known_vaults
                        .iter()
                        .find(|v| v.vault_id == gid)
                        .map(|v| v.display_name.clone())
                        .unwrap_or_else(|| gid.to_string())
                });
                let proj_name_for_copy = proj.name.clone();

                project_rows.push(
                    div()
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
                                .gap(px(3.0))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(ui_rem(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child(proj.name.clone()),
                                        )
                                        .child(pill_badge(
                                            format!("项目库：{pm_name}"),
                                            p.accent_soft,
                                            p.accent,
                                        ))
                                        .when_some(gm_name, |el, gm| {
                                            el.child(pill_badge(
                                                format!("全局只读：{gm}"),
                                                p.hover_bg,
                                                p.text_secondary,
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(ui_rem(11.5))
                                        .text_color(p.text_secondary)
                                        .child(format!("代码目录：{}", proj.code_root_path)),
                                ),
                        )
                        .child(
                            labeled_icon_button(
                                ("copy-agents-md-btn", idx),
                                WeftleafIcon::Copy,
                                "复制薄 AGENTS.md",
                                15.0,
                                false,
                            )
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    let snippet =
                                        format_thin_agents_md_snippet(&proj_name_for_copy);
                                    view.copy_ai_snippet(
                                        snippet,
                                        &format!("薄 AGENTS.md 片段（{proj_name_for_copy}）"),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .into_any_element(),
                );
            }
        }

        // Create Project sub-form
        let project_form =
            self.render_create_project_row(&project_mem_vaults, &global_mem_vaults, p, cx);
        project_rows.push(project_form);

        root = root.child(settings_section_card(
            "代码项目与记忆库关联",
            Some("每个项目绑定一个专属项目记忆库与可选只读全局记忆库"),
            p,
            project_rows,
        ));

        // ── Card 2: Client Bindings ──────────────────────────────────────────
        let mut binding_rows: Vec<AnyElement> = Vec::new();
        if self.ai_bindings.bindings.is_empty() {
            binding_rows.push(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("尚未创建 AI 客户端绑定。创建后可一键复制 Codex 或通用 MCP stdio 配置。")
                    .into_any_element(),
            );
        } else {
            for (idx, b) in self.ai_bindings.bindings.iter().enumerate() {
                binding_rows.push(self.render_binding_item_row(idx, b, p, cx));
            }
        }
        binding_rows.push(self.render_create_binding_row(p, cx));

        root = root.child(settings_section_card(
            "AI 客户端绑定（MCP stdio）",
            Some("连接级可撤销凭据，配置片段不含明文令牌"),
            p,
            binding_rows,
        ));

        // ── Card 3: Structured Audit Log ─────────────────────────────────────
        let mut audit_rows: Vec<AnyElement> = Vec::new();
        audit_rows.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(20.0))
                .py(px(10.0))
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child(format!(
                            "展示最近 {} 条记忆读写与鉴权审计记录（不含全文与凭据）",
                            self.ai_bindings.audit_entries.len()
                        )),
                )
                .child(
                    labeled_icon_button(
                        "refresh-ai-audit-btn",
                        WeftleafIcon::RefreshCw,
                        "刷新",
                        15.0,
                        false,
                    )
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.refresh_known_vaults(window, cx);
                        view.refresh_ai_bindings_data(cx);
                    })),
                )
                .into_any_element(),
        );

        if self.ai_bindings.audit_entries.is_empty() {
            audit_rows.push(
                div()
                    .px(px(20.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child("暂无记忆读写审计记录。")
                    .into_any_element(),
            );
        } else {
            for entry in self.ai_bindings.audit_entries.iter().take(12) {
                audit_rows.push(render_audit_entry_row(entry, p));
            }
        }

        root = root.child(settings_section_card(
            "结构化读写审计流水",
            Some("可观测客户端实际调用、结果状态、耗时与条数"),
            p,
            audit_rows,
        ));

        root.into_any_element()
    }

    fn render_create_project_row(
        &self,
        project_mem_vaults: &[&VaultSummary],
        global_mem_vaults: &[&VaultSummary],
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut container = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(20.0))
            .py(px(14.0))
            .bg(p.sidebar_bg.opacity(0.45));

        container = container.child(
            div()
                .text_size(ui_rem(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child("新建代码项目绑定"),
        );

        // Row: Project Name + Code Root + Browse
        container = container.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(180.0))
                        .flex_none()
                        .child(Input::new(&self.ai_bindings.project_name_input).small()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.ai_bindings.project_code_root_input).small()),
                )
                .child(
                    labeled_icon_button(
                        "browse-project-code-root-btn",
                        WeftleafIcon::FolderOpen,
                        "浏览目录",
                        15.0,
                        false,
                    )
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.prompt_project_code_root(window, cx);
                    })),
                ),
        );

        // Project memory vault selector pills (auto-create managed vault by default)
        let mut pm_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child("项目记忆库："),
            )
            .child({
                let selected = self.ai_bindings.auto_create_project_vault
                    || self.ai_bindings.selected_project_vault_id.is_none();
                div()
                    .id("select-proj-vault-auto")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(11.5))
                    .bg(if selected { p.accent_soft } else { p.surface })
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .text_color(if selected { p.accent } else { p.text_primary })
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.ai_bindings.auto_create_project_vault = true;
                        cx.notify();
                    }))
                    .child("自动创建（统一托管）")
            });
        for (idx, v) in project_mem_vaults.iter().enumerate() {
            let vid = v.vault_id;
            let selected = !self.ai_bindings.auto_create_project_vault
                && self.ai_bindings.selected_project_vault_id == Some(vid);
            pm_pills = pm_pills.child(
                div()
                    .id(("select-proj-vault", idx))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(11.5))
                    .bg(if selected { p.accent_soft } else { p.surface })
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .text_color(if selected { p.accent } else { p.text_primary })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.ai_bindings.auto_create_project_vault = false;
                        view.ai_bindings.selected_project_vault_id = Some(vid);
                        cx.notify();
                    }))
                    .child(v.display_name.clone()),
            );
        }
        container = container.child(pm_pills);

        // Optional global memory vault selector pills
        let mut gm_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child("全局记忆库（只读）："),
            )
            .child({
                let selected = !self.ai_bindings.auto_create_global_vault
                    && self.ai_bindings.selected_global_vault_id.is_none();
                div()
                    .id("select-global-vault-none")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(11.5))
                    .bg(if selected { p.accent_soft } else { p.surface })
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .text_color(if selected { p.accent } else { p.text_primary })
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.ai_bindings.auto_create_global_vault = false;
                        view.ai_bindings.selected_global_vault_id = None;
                        cx.notify();
                    }))
                    .child("不挂载")
            });
        if global_mem_vaults.is_empty() {
            let selected = self.ai_bindings.auto_create_global_vault;
            gm_pills = gm_pills.child(
                div()
                    .id("select-global-vault-auto")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(11.5))
                    .bg(if selected { p.accent_soft } else { p.surface })
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .text_color(if selected { p.accent } else { p.text_primary })
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.ai_bindings.auto_create_global_vault = true;
                        view.ai_bindings.selected_global_vault_id = None;
                        cx.notify();
                    }))
                    .child("自动创建并挂载全局记忆库"),
            );
        } else {
            for (idx, v) in global_mem_vaults.iter().enumerate() {
                let vid = v.vault_id;
                let selected = self.ai_bindings.selected_global_vault_id == Some(vid);
                gm_pills = gm_pills.child(
                    div()
                        .id(("select-global-vault", idx))
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .text_size(ui_rem(11.5))
                        .bg(if selected { p.accent_soft } else { p.surface })
                        .border_1()
                        .border_color(if selected { p.accent } else { p.border })
                        .text_color(if selected { p.accent } else { p.text_primary })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.ai_bindings.auto_create_global_vault = true;
                            view.ai_bindings.selected_global_vault_id = Some(vid);
                            cx.notify();
                        }))
                        .child(v.display_name.clone()),
                );
            }
        }
        container = container.child(gm_pills);

        container = container.child(
            div().flex().flex_row().justify_end().child(
                Button::new("submit-create-project-btn")
                    .xsmall()
                    .primary()
                    .disabled(self.ai_bindings.busy)
                    .label("创建项目关联")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.submit_create_project(window, cx);
                    })),
            ),
        );

        container.into_any_element()
    }

    fn render_binding_item_row(
        &self,
        idx: usize,
        b: &ClientBindingSummary,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = b.status == BindingStatus::Active;
        let bid = b.binding_id;
        let project_name = self
            .ai_bindings
            .projects
            .iter()
            .find(|proj| proj.project_id == b.project_id)
            .map(|proj| proj.name.clone())
            .unwrap_or_else(|| b.project_id.to_string());
        let project_name_copy = project_name.clone();

        let status_badge = if active {
            pill_badge("活跃", p.status_ok.opacity(0.14), p.status_ok)
        } else {
            pill_badge("已撤销", p.status_err_bg, p.status_err)
        };

        let mut row = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(20.0))
            .py(px(12.0));

        // Top info line
        row = row.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(ui_rem(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(b.display_name.clone()),
                        )
                        .child(status_badge)
                        .child(pill_badge(
                            format!("项目：{project_name}"),
                            p.hover_bg,
                            p.text_secondary,
                        ))
                        .child(pill_badge(
                            format!("上限 {} KiB", b.max_output_bytes / 1024),
                            p.hover_bg,
                            p.text_secondary,
                        )),
                )
                .when(active, |el| {
                    el.child(
                        labeled_icon_button(
                            ("revoke-binding-btn", idx),
                            WeftleafIcon::Trash2,
                            "撤销绑定",
                            15.0,
                            false,
                        )
                        .xsmall()
                        .ghost()
                        .disabled(self.ai_bindings.busy)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.revoke_binding_from_ui(bid, cx);
                        })),
                    )
                }),
        );

        // Binding ID + live permission switches (when active)
        row = row.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(ui_rem(11.0))
                        .text_color(p.text_secondary)
                        .child(format!("Binding ID：{bid}")),
                )
                .when(active, |el| {
                    let allow_write = b.allow_project_write;
                    let allow_global = b.allow_global_read;
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(ui_rem(11.5))
                                            .text_color(p.text_secondary)
                                            .child("项目自主写入"),
                                    )
                                    .child(
                                        Switch::new(("binding-write-switch", idx))
                                            .checked(allow_write)
                                            .disabled(self.ai_bindings.busy)
                                            .on_click(cx.listener(move |view, checked, _, cx| {
                                                view.update_binding_permissions(
                                                    bid,
                                                    Some(*checked),
                                                    None,
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(ui_rem(11.5))
                                            .text_color(p.text_secondary)
                                            .child("全局只读挂载"),
                                    )
                                    .child(
                                        Switch::new(("binding-global-switch", idx))
                                            .checked(allow_global)
                                            .disabled(self.ai_bindings.busy)
                                            .on_click(cx.listener(move |view, checked, _, cx| {
                                                view.update_binding_permissions(
                                                    bid,
                                                    None,
                                                    Some(*checked),
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                }),
        );

        // One-click copy buttons for active bindings (Codex TOML, codex mcp add, generic JSON, thin AGENTS.md)
        if active {
            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        labeled_icon_button(
                            ("copy-codex-toml-btn", idx),
                            WeftleafIcon::Copy,
                            "复制 Codex TOML",
                            14.5,
                            false,
                        )
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let (cli, prof) = view.current_cli_and_profile_for_snippets();
                            let snippet = format_codex_mcp_toml_snippet(&cli, bid, prof.as_deref());
                            view.copy_ai_snippet(snippet, "Codex config.toml MCP 配置", cx);
                        })),
                    )
                    .child(
                        labeled_icon_button(
                            ("copy-codex-cmd-btn", idx),
                            WeftleafIcon::SquareTerminal,
                            "复制 codex mcp add",
                            14.5,
                            false,
                        )
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let (cli, prof) = view.current_cli_and_profile_for_snippets();
                            let snippet = format_codex_mcp_add_command(&cli, bid, prof.as_deref());
                            view.copy_ai_snippet(snippet, "codex mcp add 命令", cx);
                        })),
                    )
                    .child(
                        labeled_icon_button(
                            ("copy-generic-json-btn", idx),
                            WeftleafIcon::Copy,
                            "复制通用 JSON",
                            14.5,
                            false,
                        )
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let (cli, prof) = view.current_cli_and_profile_for_snippets();
                            let snippet =
                                format_generic_mcp_json_snippet(&cli, bid, prof.as_deref());
                            view.copy_ai_snippet(snippet, "通用 mcpServers JSON 配置", cx);
                        })),
                    )
                    .child(
                        labeled_icon_button(
                            ("copy-binding-agents-btn", idx),
                            WeftleafIcon::Copy,
                            "复制薄 AGENTS.md",
                            14.5,
                            false,
                        )
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let snippet = format_thin_agents_md_snippet(&project_name_copy);
                            view.copy_ai_snippet(
                                snippet,
                                &format!("薄 AGENTS.md 片段（{project_name_copy}）"),
                                cx,
                            );
                        })),
                    ),
            );
        }

        row.into_any_element()
    }

    fn render_create_binding_row(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let mut container = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(20.0))
            .py(px(14.0))
            .bg(p.sidebar_bg.opacity(0.45));

        container = container.child(
            div()
                .text_size(ui_rem(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child("新建客户端绑定"),
        );

        if self.ai_bindings.projects.is_empty() {
            return container
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child("请先在上方创建一个代码项目关联，再为其签发可撤销客户端绑定。"),
                )
                .into_any_element();
        }

        // Target project pills
        let mut proj_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child("目标项目："),
            );
        for (idx, proj) in self.ai_bindings.projects.iter().enumerate() {
            let pid = proj.project_id;
            let selected = self.ai_bindings.selected_binding_project_id == Some(pid);
            proj_pills = proj_pills.child(
                div()
                    .id(("select-bind-proj", idx))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(11.5))
                    .bg(if selected { p.accent_soft } else { p.surface })
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .text_color(if selected { p.accent } else { p.text_primary })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.ai_bindings.selected_binding_project_id = Some(pid);
                        cx.notify();
                    }))
                    .child(proj.name.clone()),
            );
        }
        container = container.child(proj_pills);

        // Name + switches + submit
        container = container.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(200.0))
                        .child(Input::new(&self.ai_bindings.binding_name_input).small()),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(14.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(ui_rem(12.0))
                                        .text_color(p.text_primary)
                                        .child("允许自主记录项目经验"),
                                )
                                .child(
                                    Switch::new("new-binding-allow-write")
                                        .checked(self.ai_bindings.allow_project_write)
                                        .on_click(cx.listener(|view, checked, _, cx| {
                                            view.ai_bindings.allow_project_write = *checked;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(ui_rem(12.0))
                                        .text_color(p.text_primary)
                                        .child("只读挂载全局记忆库"),
                                )
                                .child(
                                    Switch::new("new-binding-allow-global")
                                        .checked(self.ai_bindings.allow_global_read)
                                        .on_click(cx.listener(|view, checked, _, cx| {
                                            view.ai_bindings.allow_global_read = *checked;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .child(
                    Button::new("submit-create-binding-btn")
                        .xsmall()
                        .primary()
                        .disabled(self.ai_bindings.busy)
                        .label("创建绑定")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.submit_create_client_binding(window, cx);
                        })),
                ),
        );

        container.into_any_element()
    }
}

fn render_audit_entry_row(entry: &MemoryAuditEntry, p: WeftleafPalette) -> AnyElement {
    let is_ok = matches!(entry.outcome.as_str(), "ok" | "success" | "complete");
    let badge_fg = if is_ok { p.status_ok } else { p.status_warn };
    let badge_bg = if is_ok {
        p.status_ok.opacity(0.14)
    } else {
        p.status_warn_bg
    };

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(20.0))
        .py(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .min_w_0()
                .child(pill_badge(
                    format_audit_outcome_label(&entry.outcome),
                    badge_bg,
                    badge_fg,
                ))
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(entry.action.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(ui_rem(11.0))
                        .text_color(p.text_secondary)
                        .child(format!(
                            "actor={} items={} {}ms{}",
                            entry.actor_kind,
                            entry.item_count,
                            entry.latency_ms,
                            entry
                                .detail_code
                                .as_deref()
                                .map(|c| format!(" ({c})"))
                                .unwrap_or_default()
                        )),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn resolves_sibling_cli_path_for_current_exe() {
        let exe = PathBuf::from(r"C:\Tools\Weftleaf\weftleaf.exe");
        let resolved = resolve_sibling_cli_path(Some(&exe));
        assert!(resolved.ends_with("weftleaf-cli.exe") || resolved.ends_with("weftleaf-cli"));
        assert!(resolved.contains("Weftleaf"));
    }

    #[test]
    fn custom_profile_arg_omits_default_and_includes_override() {
        let def = PathBuf::from(r"C:\Users\Alice\AppData\Local\Weftleaf\profile");
        let custom = PathBuf::from(r"C:\Temp\weftleaf-isolated");
        assert_eq!(detect_custom_profile_arg(&def, Some(&def)), None);
        assert_eq!(
            detect_custom_profile_arg(&custom, Some(&def)).as_deref(),
            Some(r"C:\Temp\weftleaf-isolated")
        );
    }

    #[test]
    fn toggle_allowed_tools_strictly_matches_write_flag() {
        let ro = effective_allowed_tools_for_toggle(false);
        assert!(!ro.iter().any(|t| t == "memory_write"));
        assert_eq!(ro.len(), 3);

        let rw = effective_allowed_tools_for_toggle(true);
        assert!(rw.iter().any(|t| t == "memory_write"));
        assert_eq!(rw.len(), 4);
    }

    #[test]
    fn audit_outcome_labels_cover_known_and_unknown_values() {
        assert_eq!(format_audit_outcome_label("ok"), "成功");
        assert_eq!(format_audit_outcome_label("denied"), "已拒绝");
        assert_eq!(format_audit_outcome_label("stale"), "版本过期");
        assert_eq!(format_audit_outcome_label("other"), "记录");
    }
}
