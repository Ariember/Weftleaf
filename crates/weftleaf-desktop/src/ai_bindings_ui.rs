//! Minimalist Settings → **AI 与记忆** panel.
//!
//! Answers exactly two questions with zero setup bloat:
//! 1. Who may connect (`允许外部 AI 使用记忆` switch + one-time per-client MCP setup).
//! 2. Where project memory auto-resolves (`允许自动识别的开发目录` whitelist).
//!
//! Unified memory storage location is tucked inside a collapsed-by-default Advanced section.
//! All daily browsing, editing, moving, protection, undo, and trash live in the Memory Workspace.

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
    AiClientPreset, AiClientStatus, AiClientSummary, ClientId, ConfigureMemoryStorageRequest,
    CreateAiClientRequest, MemoryStorageStatus, ProjectSummary, VaultSummary,
    WEFTLEAF_USER_PROMPT_HINT, format_client_mcp_snippet,
};
use weftleaf_protocol::ProfilePaths;

use crate::icons::{WeftleafIcon, icon_size, labeled_icon_button, sized_icon};
use crate::settings_panel::{pill_badge, settings_section_card};
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::view_models::{ActiveOverlay, SettingsSection};
use crate::views::WeftleafApp;

/// UI state owned by [`WeftleafApp`] for the streamlined Settings → AI 与记忆 panel.
pub struct AiBindingsState {
    pub storage_status: Option<MemoryStorageStatus>,
    pub projects: Vec<ProjectSummary>,
    pub clients: Vec<AiClientSummary>,
    pub selected_preset: AiClientPreset,
    pub client_name_input: Entity<InputState>,
    pub show_advanced_storage: bool,
    pub loading: bool,
    pub busy: bool,
    pub error_message: Option<String>,
    pub copied_notice: Option<String>,
}

impl AiBindingsState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let client_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选显示名称（留空则使用预设名称）")
        });
        Self {
            storage_status: None,
            projects: Vec::new(),
            clients: Vec::new(),
            selected_preset: AiClientPreset::Codex,
            client_name_input,
            show_advanced_storage: false,
            loading: false,
            busy: false,
            error_message: None,
            copied_notice: None,
        }
    }

    /// Kept for vault-refresh hook compatibility; no manual partition defaults remain.
    pub fn sync_defaults(&mut self, _known_vaults: &[VaultSummary]) {}
}

/// Resolves `weftleaf-cli.exe` adjacent to the currently running `weftleaf.exe`.
pub fn resolve_sibling_cli_path(current_exe: Option<&Path>) -> String {
    let bin_name = if cfg!(windows) {
        "weftleaf-cli.exe"
    } else {
        "weftleaf-cli"
    };
    if let Some(exe) = current_exe
        && let Some(dir) = exe.parent()
    {
        return dir.join(bin_name).to_string_lossy().into_owned();
    }
    bin_name.to_string()
}

/// Returns `Some(profile_dir)` ONLY when running against a non-default `--profile-dir`.
pub fn detect_custom_profile_arg(current_profile_dir: &Path) -> Option<String> {
    let default_paths = ProfilePaths::resolve(None).ok()?;
    let cur = current_profile_dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let def = default_paths
        .profile_dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if cur == def {
        None
    } else {
        Some(current_profile_dir.to_string_lossy().into_owned())
    }
}

pub fn format_relative_time_zh(timestamp_ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let diff_secs = (now - timestamp_ms).max(0) / 1000;
    if diff_secs < 60 {
        "刚刚".to_string()
    } else if diff_secs < 3600 {
        format!("{} 分钟前", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{} 小时前", diff_secs / 3600)
    } else {
        format!("{} 天前", diff_secs / 86_400)
    }
}

impl WeftleafApp {
    /// Opens Settings directly to the **AI 与记忆** section and refreshes live data.
    pub(crate) fn open_settings_ai_bindings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.settings_section = SettingsSection::AiAndMemory;
        self.refresh_known_vaults(window, cx);
        self.refresh_ai_bindings_data(cx);
        cx.notify();
    }

    /// Loads memory storage status, authorized dev roots, projects, and AI clients from `weftleafd`.
    pub(crate) fn refresh_ai_bindings_data(&mut self, cx: &mut Context<Self>) {
        self.latest_ai_bindings_seq = self.latest_ai_bindings_seq.saturating_add(1);
        let seq = self.latest_ai_bindings_seq;
        self.ai_bindings.loading = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();

        let task = cx.spawn(async move |this, cx| {
            let storage_res = client.get_memory_storage_status().await;
            let projects_res = client.list_projects().await;
            let clients_res = client.list_ai_clients().await;
            let _ = this.update(cx, |view, cx| {
                if view.latest_ai_bindings_seq != seq {
                    return;
                }
                view.ai_bindings.loading = false;
                match (storage_res, projects_res, clients_res) {
                    (Ok(storage), Ok(projects), Ok(clients)) => {
                        view.ai_bindings.storage_status = Some(storage);
                        view.ai_bindings.projects = projects;
                        view.ai_bindings.clients = clients;
                    }
                    (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                        view.ai_bindings.error_message = Some(format!("加载 AI 记忆设置失败：{e}"));
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
    }

    fn toggle_memory_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.ai_bindings.busy {
            return;
        }
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = client
                .configure_memory_storage(ConfigureMemoryStorageRequest {
                    root_dir: None,
                    memory_enabled: Some(enabled),
                    allowed_project_roots: None,
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(status) => {
                        view.ai_bindings.storage_status = Some(status);
                        view.ai_bindings.copied_notice = Some(if enabled {
                            "已开启外部 AI 记忆访问".to_string()
                        } else {
                            "已暂停外部 AI 记忆访问（本地工作区仍可自由浏览与编辑）".to_string()
                        });
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(format!("切换开关失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
        cx.notify();
    }

    fn submit_create_ai_client(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_bindings.busy {
            return;
        }
        let preset = self.ai_bindings.selected_preset;
        let custom_name = self
            .ai_bindings
            .client_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let display_name = (!custom_name.is_empty()).then_some(custom_name);

        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();
        let profile_dir = self.service_client.profile_dir().to_path_buf();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_ai_client(CreateAiClientRequest {
                    preset,
                    display_name,
                    slug: None,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(created) => {
                        let save_res = ProfilePaths::resolve(Some(&profile_dir)).and_then(|p| {
                            p.save_client_token(&created.client.slug, &created.raw_token)
                        });
                        match save_res {
                            Ok(_) => {
                                let (cli, prof) = view.current_cli_and_profile_for_snippets();
                                let snippet = format_client_mcp_snippet(
                                    created.client.preset,
                                    &cli,
                                    &created.client.slug,
                                    prof.as_deref(),
                                );
                                cx.write_to_clipboard(ClipboardItem::new_string(snippet));
                                view.ai_bindings
                                    .client_name_input
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                view.ai_bindings.copied_notice = Some(format!(
                                    "已添加「{}」并自动复制配置片段（令牌已保存在本机，配置不含明文密钥）",
                                    created.client.display_name
                                ));
                                view.refresh_ai_bindings_data(cx);
                            }
                            Err(err) => {
                                view.ai_bindings.error_message = Some(format!(
                                    "客户端已创建，但写入本机凭据文件失败：{err}"
                                ));
                            }
                        }
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(format!("添加客户端失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
        cx.notify();
    }

    fn revoke_ai_client_from_ui(&mut self, client_id: ClientId, cx: &mut Context<Self>) {
        if self.ai_bindings.busy {
            return;
        }
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();
        let profile_dir = self.service_client.profile_dir().to_path_buf();

        let task = cx.spawn(async move |this, cx| {
            let res = client.revoke_ai_client(client_id).await;
            let _ = this.update(cx, |view, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(revoked) => {
                        if let Ok(p) = ProfilePaths::resolve(Some(&profile_dir)) {
                            p.remove_client_token(&revoked.slug);
                        }
                        view.ai_bindings.copied_notice =
                            Some(format!("已撤销「{}」的访问凭据", revoked.display_name));
                        view.refresh_ai_bindings_data(cx);
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(format!("撤销客户端失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
        cx.notify();
    }

    fn prompt_add_allowed_project_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择允许自动识别项目记忆的开发目录（例如 E:\\code）".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |view, _window, cx| {
                let mut roots = view
                    .ai_bindings
                    .storage_status
                    .as_ref()
                    .map(|s| s.allowed_project_roots.clone())
                    .unwrap_or_default();
                roots.push(chosen.to_string_lossy().into_owned());
                view.apply_allowed_project_roots(roots, cx);
            });
        });
        self._ai_bindings_task = Some(task);
    }

    fn remove_allowed_project_root(&mut self, idx: usize, cx: &mut Context<Self>) {
        let mut roots = self
            .ai_bindings
            .storage_status
            .as_ref()
            .map(|s| s.allowed_project_roots.clone())
            .unwrap_or_default();
        if idx < roots.len() {
            roots.remove(idx);
            self.apply_allowed_project_roots(roots, cx);
        }
    }

    fn apply_allowed_project_roots(&mut self, roots: Vec<String>, cx: &mut Context<Self>) {
        if self.ai_bindings.busy {
            return;
        }
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = client
                .configure_memory_storage(ConfigureMemoryStorageRequest {
                    root_dir: None,
                    memory_enabled: None,
                    allowed_project_roots: Some(roots),
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(status) => {
                        view.ai_bindings.storage_status = Some(status);
                        view.ai_bindings.copied_notice =
                            Some("已更新允许自动识别的开发目录".to_string());
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(format!("更新开发目录失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
        cx.notify();
    }

    fn prompt_memory_root_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择统一记忆库存放目录".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_memory_root_dir(Some(chosen.to_string_lossy().into_owned()), window, cx);
            });
        });
        self._ai_bindings_task = Some(task);
    }

    fn apply_memory_root_dir(
        &mut self,
        root_dir: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ai_bindings.busy {
            return;
        }
        self.ai_bindings.busy = true;
        self.ai_bindings.error_message = None;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .configure_memory_storage(ConfigureMemoryStorageRequest {
                    root_dir: Some(root_dir),
                    memory_enabled: None,
                    allowed_project_roots: None,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.ai_bindings.busy = false;
                match res {
                    Ok(status) => {
                        let shown = status.root_path.clone();
                        view.ai_bindings.storage_status = Some(status);
                        view.ai_bindings.copied_notice =
                            Some(format!("已切换记忆库目录至：{shown}（未删除旧目录文件）"));
                        view.refresh_known_vaults(window, cx);
                    }
                    Err(err) => {
                        view.ai_bindings.error_message = Some(format!("切换存放位置失败：{err}"));
                    }
                }
                cx.notify();
            });
        });
        self._ai_bindings_task = Some(task);
        cx.notify();
    }

    fn current_cli_and_profile_for_snippets(&self) -> (String, Option<String>) {
        let cli_path = resolve_sibling_cli_path(std::env::current_exe().ok().as_deref());
        let custom_profile = detect_custom_profile_arg(&self.service_client.profile_dir());
        (cli_path, custom_profile)
    }

    fn copy_ai_snippet(&mut self, text: String, label: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.ai_bindings.copied_notice = Some(format!("已复制：{label}"));
        self.ai_bindings.error_message = None;
        cx.notify();
    }

    /// Renders the streamlined Settings → **AI 与记忆** content pane.
    pub(crate) fn render_settings_ai_and_memory(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let storage = self.ai_bindings.storage_status.as_ref();
        let memory_enabled = storage.is_none_or(|s| s.memory_enabled);

        let mut root = div().flex().flex_col().gap(px(18.0));

        root = root.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(radius::MD)
                .bg(p.status_warn_bg)
                .border_1()
                .border_color(p.status_warn_border)
                .child(
                    sized_icon(WeftleafIcon::TriangleAlert, icon_size::BADGE)
                        .text_color(p.status_warn),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(ui_rem(12.0))
                        .text_color(p.status_warn)
                        .child(
                            "AI 与记忆功能仍在开发中，当前仅供体验测试，界面、接口与配置格式可能随版本调整。",
                        ),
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

        // ── Card 1: Master Switch ────────────────────────────────────────────
        let switch_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(ui_rem(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("允许外部 AI 使用记忆"),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child("开启后，下方接入的客户端可自主维护当前项目与全局记忆，跨客户端即时共享；关闭后立即阻断外部访问，个人笔记库始终完全隔离。"),
                    ),
            )
            .child(
                Switch::new("memory-master-switch")
                    .checked(memory_enabled)
                    .disabled(self.ai_bindings.busy)
                    .on_click(cx.listener(|view, checked, _, cx| {
                        view.toggle_memory_enabled(*checked, cx);
                    })),
            )
            .into_any_element();

        root = root.child(settings_section_card(
            "AI 记忆总开关",
            None,
            p,
            vec![switch_row],
        ));

        // ── Card 2: External AI Clients (Configure Once per Client) ──────────
        root = root.child(self.render_clients_card(p, cx));

        // ── Card 3: Authorized Dev Directories for Auto Project Detection ────
        root = root.child(self.render_allowed_roots_card(p, cx));

        // ── Card 4: Collapsed-by-Default Advanced Storage Location ───────────
        root = root.child(self.render_advanced_storage_card(p, cx));

        root.into_any_element()
    }

    fn render_clients_card(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();

        if self.ai_bindings.clients.is_empty() {
            rows.push(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child(if self.ai_bindings.loading {
                        "正在加载已接入客户端…"
                    } else {
                        "尚未接入外部 AI 客户端。在下方选择客户端类型并添加，每个客户端只需配置一次即可在所有授权仓库中自动使用记忆。"
                    })
                    .into_any_element(),
            );
        } else {
            for (idx, c) in self.ai_bindings.clients.iter().enumerate() {
                rows.push(self.render_client_row(idx, c, p, cx));
            }
        }

        // Add client bar
        let mut preset_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (p_idx, preset) in AiClientPreset::ALL.into_iter().enumerate() {
            let selected = self.ai_bindings.selected_preset == preset;
            preset_pills = preset_pills.child(
                div()
                    .id(("client-preset-pill", p_idx))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(12.0))
                    .bg(if selected { p.accent_soft } else { p.surface })
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .text_color(if selected { p.accent } else { p.text_primary })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.ai_bindings.selected_preset = preset;
                        cx.notify();
                    }))
                    .child(preset.default_display_name()),
            );
        }

        rows.push(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .px(px(20.0))
                .py(px(14.0))
                .bg(p.sidebar_bg.opacity(0.45))
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("添加 AI 客户端"),
                )
                .child(preset_pills)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.ai_bindings.client_name_input).small()),
                        )
                        .child(
                            Button::new("submit-create-ai-client-btn")
                                .xsmall()
                                .primary()
                                .disabled(self.ai_bindings.busy)
                                .label("添加并复制配置")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.submit_create_ai_client(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        );

        // Optional single-line user-level prompt hint
        rows.push(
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
                                .text_size(ui_rem(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(
                                    "可选 · 客户端全局提示词（贴入用户级指令即可，无需逐仓库配置）",
                                ),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.5))
                                .text_color(p.text_secondary)
                                .child(WEFTLEAF_USER_PROMPT_HINT),
                        ),
                )
                .child(
                    labeled_icon_button(
                        "copy-user-prompt-hint-btn",
                        WeftleafIcon::Copy,
                        "复制提示词",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.copy_ai_snippet(
                            WEFTLEAF_USER_PROMPT_HINT.to_string(),
                            "客户端全局提示词",
                            cx,
                        );
                    })),
                )
                .into_any_element(),
        );

        settings_section_card(
            "外部 AI 客户端",
            Some("每客户端配置一次，令牌存于本机且随时可撤销"),
            p,
            rows,
        )
        .into_any_element()
    }

    fn render_client_row(
        &self,
        idx: usize,
        c: &AiClientSummary,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = c.status == AiClientStatus::Active;
        let cid = c.client_id;
        let preset = c.preset;
        let slug = c.slug.clone();

        let status_badge = if active {
            pill_badge("活跃", p.status_ok.opacity(0.14), p.status_ok)
        } else {
            pill_badge("已撤销", p.status_err_bg, p.status_err)
        };

        let meta_line = match (&c.last_project_name, c.last_tool_call_at_ms) {
            (Some(proj), Some(ts)) => {
                format!(
                    "最近项目：{proj} · 最近调用：{}",
                    format_relative_time_zh(ts)
                )
            }
            (None, Some(ts)) => {
                format!(
                    "最近模式：全局记忆 · 最近调用：{}",
                    format_relative_time_zh(ts)
                )
            }
            (Some(proj), None) => format!("最近定位项目：{proj}"),
            (None, None) => "尚未收到工具调用".to_string(),
        };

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
                    .gap(px(4.0))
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
                                    .child(c.display_name.clone()),
                            )
                            .child(status_badge)
                            .child(pill_badge(
                                format!("--client {}", c.slug),
                                p.hover_bg,
                                p.text_secondary,
                            )),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(meta_line),
                    ),
            )
            .when(active, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_none()
                        .child(
                            labeled_icon_button(
                                ("copy-client-snippet-btn", idx),
                                WeftleafIcon::Copy,
                                preset.snippet_label_zh(),
                                14.0,
                                false,
                            )
                            .xsmall()
                            .outline()
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    let (cli, prof) = view.current_cli_and_profile_for_snippets();
                                    let snippet = format_client_mcp_snippet(
                                        preset,
                                        &cli,
                                        &slug,
                                        prof.as_deref(),
                                    );
                                    view.copy_ai_snippet(snippet, preset.snippet_label_zh(), cx);
                                },
                            )),
                        )
                        .child(
                            labeled_icon_button(
                                ("revoke-client-btn", idx),
                                WeftleafIcon::Trash2,
                                "撤销",
                                14.0,
                                false,
                            )
                            .xsmall()
                            .ghost()
                            .disabled(self.ai_bindings.busy)
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.revoke_ai_client_from_ui(cid, cx);
                                },
                            )),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_allowed_roots_card(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let roots = self
            .ai_bindings
            .storage_status
            .as_ref()
            .map(|s| s.allowed_project_roots.as_slice())
            .unwrap_or(&[]);

        let mut rows: Vec<AnyElement> = Vec::new();
        if roots.is_empty() {
            rows.push(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child("尚未添加开发目录。添加代码总目录（如 E:\\code）后，外部 AI 在其下任意仓库工作时都会自动定位对应项目记忆；未添加时仅使用全局记忆。")
                    .into_any_element(),
            );
        } else {
            for (idx, dir) in roots.iter().enumerate() {
                rows.push(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .px(px(20.0))
                        .py(px(10.0))
                        .child(
                            div()
                                .truncate()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui_rem(12.5))
                                .text_color(p.text_primary)
                                .child(dir.clone()),
                        )
                        .child(
                            labeled_icon_button(
                                ("remove-dev-root-btn", idx),
                                WeftleafIcon::Close,
                                "移除",
                                13.5,
                                false,
                            )
                            .xsmall()
                            .ghost()
                            .disabled(self.ai_bindings.busy)
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.remove_allowed_project_root(idx, cx);
                                },
                            )),
                        )
                        .into_any_element(),
                );
            }
        }

        rows.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(20.0))
                .py(px(12.0))
                .bg(p.sidebar_bg.opacity(0.45))
                .child(
                    div()
                        .text_size(ui_rem(11.5))
                        .text_color(p.text_secondary)
                        .child(
                            "授权仅用于自动匹配项目记忆分区，绝不授予读取代码或个人笔记的权限。",
                        ),
                )
                .child(
                    labeled_icon_button(
                        "add-allowed-dev-root-btn",
                        WeftleafIcon::FolderOpen,
                        "添加开发目录",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .primary()
                    .disabled(self.ai_bindings.busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.prompt_add_allowed_project_root(window, cx);
                    })),
                )
                .into_any_element(),
        );

        settings_section_card(
            "允许自动识别的开发目录",
            Some("决定外部 AI 可以在哪些代码目录下自动识别项目记忆"),
            p,
            rows,
        )
        .into_any_element()
    }

    fn render_advanced_storage_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let storage = self.ai_bindings.storage_status.as_ref();
        let root_display = storage.map(|s| s.root_path.clone()).unwrap_or_else(|| {
            self.service_client
                .default_memory_root_dir()
                .to_string_lossy()
                .into_owned()
        });
        let is_default = storage.is_none_or(|s| s.is_default);
        let root_for_reveal = root_display.clone();
        let expanded = self.ai_bindings.show_advanced_storage;

        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            div()
                .id("toggle-advanced-memory-storage")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .px(px(20.0))
                .py(px(12.0))
                .cursor_pointer()
                .on_click(cx.listener(|view, _, _, cx| {
                    view.ai_bindings.show_advanced_storage =
                        !view.ai_bindings.show_advanced_storage;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(ui_rem(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child("高级 · 记忆库存放位置"),
                        )
                        .child(pill_badge(
                            if is_default {
                                "默认位置"
                            } else {
                                "自定义"
                            },
                            p.hover_bg,
                            p.text_secondary,
                        )),
                )
                .child(
                    div()
                        .text_size(ui_rem(11.5))
                        .text_color(p.text_secondary)
                        .child(if expanded { "收起 ▲" } else { "展开 ▼" }),
                )
                .into_any_element(),
        );

        if expanded {
            rows.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .bg(p.sidebar_bg.opacity(0.45))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_primary)
                                    .child(root_display),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(
                                        "内含 global/ 与 projects/，切换目录时不删除旧目录文件。",
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .flex_none()
                            .child(
                                labeled_icon_button(
                                    "mem-storage-browse-btn",
                                    WeftleafIcon::FolderOpen,
                                    "更改位置",
                                    14.0,
                                    false,
                                )
                                .xsmall()
                                .outline()
                                .disabled(self.ai_bindings.busy)
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.prompt_memory_root_dir(window, cx);
                                    },
                                )),
                            )
                            .child(
                                labeled_icon_button(
                                    "mem-storage-reveal-btn",
                                    WeftleafIcon::FolderSearch,
                                    "打开目录",
                                    14.0,
                                    false,
                                )
                                .xsmall()
                                .ghost()
                                .on_click(move |_, _, cx| {
                                    let path = Path::new(&root_for_reveal);
                                    let _ = std::fs::create_dir_all(path);
                                    cx.reveal_path(path);
                                }),
                            )
                            .when(!is_default, |el| {
                                el.child(
                                    labeled_icon_button(
                                        "mem-storage-reset-btn",
                                        WeftleafIcon::RotateCcw,
                                        "恢复默认",
                                        14.0,
                                        false,
                                    )
                                    .xsmall()
                                    .ghost()
                                    .disabled(self.ai_bindings.busy)
                                    .on_click(cx.listener(
                                        |view, _, window, cx| {
                                            view.apply_memory_root_dir(None, window, cx);
                                        },
                                    )),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }

        settings_section_card("存储与高级", None, p, rows).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_sibling_cli_path_for_current_exe() {
        let exe = Path::new(r"C:\Program Files\Weftleaf\weftleaf.exe");
        let resolved = resolve_sibling_cli_path(Some(exe));
        assert!(resolved.ends_with("weftleaf-cli.exe") || resolved.ends_with("weftleaf-cli"));
    }

    #[test]
    fn custom_profile_arg_omits_default_and_includes_override() {
        if let Ok(def) = ProfilePaths::resolve(None) {
            assert_eq!(detect_custom_profile_arg(&def.profile_dir), None);
        }
        let custom = Path::new(r"C:\Temp\weftleaf-custom-profile-test");
        assert_eq!(
            detect_custom_profile_arg(custom).as_deref(),
            Some(r"C:\Temp\weftleaf-custom-profile-test")
        );
    }
}
