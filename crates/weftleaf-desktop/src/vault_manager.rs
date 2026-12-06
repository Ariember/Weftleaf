//! Obsidian-inspired local Vault Switcher popover (bottom of sidebar) and
//! Manage Vaults modal (`管理仓库...`), supporting creating new local vaults,
//! adding/opening existing local folders (marked with `.weftleaf/vault.json`),
//! switching between vaults, revealing in Explorer, and removing from the list.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, AnyElement, AppContext as _, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, px,
    transparent_black,
};
use weftleaf_core::{
    CreateVaultRequest, MemoryScope, VAULT_MANIFEST_FILE, VAULT_MARKER_DIR, VaultId, VaultKind,
    VaultSummary,
};

use crate::icons::{
    WeftleafIcon, compact_icon_button, labeled_icon_button, sized_icon, status_bar_icon_button,
};
use crate::memory_ui::vault_domain_badge;
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::ui::{HoverFill, elevation, motion};
use crate::view_models::ActiveOverlay;
use crate::views::{RIBBON_WIDTH, SIDEBAR_WIDTH, WeftleafApp, app_logo};

/// Active right-hand page inside the Vault Manager modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VaultManagerPage {
    #[default]
    Home,
    Create,
}

/// UI state owned by [`WeftleafApp`] for the Vault Manager modal.
pub struct VaultManagerState {
    pub page: VaultManagerPage,
    pub create_name_input: Entity<InputState>,
    pub create_parent_dir: Option<String>,
    pub create_kind: VaultKind,
    pub create_memory_scope: Option<MemoryScope>,
    pub create_busy: bool,
    pub error_message: Option<String>,
    /// Vault whose inline `⋮` action strip is currently expanded in the left list.
    pub menu_vault_id: Option<VaultId>,
    _subscriptions: Vec<Subscription>,
}

impl VaultManagerState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let create_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("仓库名称"));
        let name_sub = cx.subscribe_in(
            &create_name_input,
            window,
            |view, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if view.vault_manager.error_message.is_some() {
                        view.vault_manager.error_message = None;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. }
                    if matches!(view.active_overlay, Some(ActiveOverlay::VaultManager))
                        && view.vault_manager.page == VaultManagerPage::Create =>
                {
                    view.submit_create_vault(window, cx);
                }
                _ => {}
            },
        );
        Self {
            page: VaultManagerPage::Home,
            create_name_input,
            create_parent_dir: None,
            create_kind: VaultKind::Notes,
            create_memory_scope: None,
            create_busy: false,
            error_message: None,
            menu_vault_id: None,
            _subscriptions: vec![name_sub],
        }
    }
}

/// Formats the target folder preview path when creating a new local vault.
pub(crate) fn preview_create_vault_path(parent_dir: &str, name: &str) -> Option<String> {
    let parent = parent_dir.trim();
    let name = name.trim();
    if parent.is_empty() || name.is_empty() {
        return None;
    }
    let joined: PathBuf = Path::new(parent).join(name);
    Some(joined.to_string_lossy().into_owned())
}

/// Returns the vault list displayed in the switcher, ensuring the currently open vault is always
/// included even if the background `list_vaults` refresh is still in flight.
pub(crate) fn effective_vault_list(
    known: &[VaultSummary],
    active: Option<&VaultSummary>,
) -> Vec<VaultSummary> {
    let mut out = known.to_vec();
    if let Some(cur) = active
        && !out.iter().any(|v| v.vault_id == cur.vault_id)
    {
        out.insert(0, cur.clone());
    }
    out
}

impl WeftleafApp {
    /// Refreshes the list of registered vaults from `weftleafd`.
    pub(crate) fn refresh_known_vaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.known_vaults_loading = true;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.list_vaults().await;
            let _ = this.update_in(cx, |view, _window, cx| {
                view.known_vaults_loading = false;
                if let Ok(vaults) = res {
                    view.known_vaults = vaults;
                    view.ai_bindings.sync_defaults(&view.known_vaults);
                }
                cx.notify();
            });
        });
        self._vault_list_task = Some(task);
    }

    pub(crate) fn toggle_vault_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault_switcher_open {
            self.vault_switcher_open = false;
            cx.notify();
            return;
        }
        self.vault_switcher_open = true;
        self.refresh_known_vaults(window, cx);
        cx.notify();
    }

    pub(crate) fn close_vault_switcher(&mut self, cx: &mut Context<Self>) {
        if self.vault_switcher_open {
            self.vault_switcher_open = false;
            cx.notify();
        }
    }

    pub(crate) fn open_vault_manager(
        &mut self,
        initial_page: VaultManagerPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vault_switcher_open = false;
        self.vault_manager.page = initial_page;
        self.vault_manager.error_message = None;
        self.vault_manager.menu_vault_id = None;
        if initial_page == VaultManagerPage::Create {
            self.prepare_create_vault_page(window, cx);
        }
        self.active_overlay = Some(ActiveOverlay::VaultManager);
        self.refresh_known_vaults(window, cx);
        cx.notify();
    }

    pub(crate) fn enter_create_vault_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vault_manager.page = VaultManagerPage::Create;
        self.vault_manager.error_message = None;
        self.vault_manager.menu_vault_id = None;
        self.prepare_create_vault_page(window, cx);
        cx.notify();
    }

    fn prepare_create_vault_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault_manager.create_parent_dir.is_none() {
            self.vault_manager.create_parent_dir = self.default_parent_dir_for_create_kind(
                self.vault_manager.create_kind,
                self.vault_manager.create_memory_scope,
            );
        }
        self.vault_manager
            .create_name_input
            .update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
    }

    fn default_parent_dir_for_create_kind(
        &self,
        kind: VaultKind,
        scope: Option<MemoryScope>,
    ) -> Option<String> {
        if kind == VaultKind::Memory {
            let managed_root = self.effective_managed_memory_root();
            let preferred = match scope {
                Some(MemoryScope::Project) => managed_root.join("projects"),
                _ => managed_root.clone(),
            };
            if preferred.is_dir() {
                return Some(preferred.to_string_lossy().into_owned());
            }
            if managed_root.is_dir() {
                return Some(managed_root.to_string_lossy().into_owned());
            }
        }
        self.vault
            .as_ref()
            .and_then(|v| Path::new(&v.root_path).parent())
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
    }

    pub(crate) fn back_to_vault_manager_home(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vault_manager.page = VaultManagerPage::Home;
        self.vault_manager.error_message = None;
        self.restore_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn prompt_create_vault_parent_dir(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择新笔记库的存放位置".into()),
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |view, _window, cx| {
                    view.vault_manager.create_parent_dir = Some(dir_str);
                    view.vault_manager.error_message = None;
                    cx.notify();
                });
            }
        });
        self._picker_task = Some(task);
    }

    pub(crate) fn submit_create_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault_manager.create_busy {
            return;
        }
        let name = self
            .vault_manager
            .create_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() {
            self.vault_manager.error_message = Some("请输入仓库名称".to_string());
            cx.notify();
            return;
        }
        let Some(parent_dir) = self
            .vault_manager
            .create_parent_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            self.vault_manager.error_message = Some("请先点击「浏览」选择仓库存放位置".to_string());
            cx.notify();
            return;
        };

        self.vault_manager.create_busy = true;
        self.vault_manager.error_message = None;
        cx.notify();

        let client = self.service_client.clone();
        let req = CreateVaultRequest {
            parent_dir,
            name,
            kind: self.vault_manager.create_kind,
            memory_scope: self.vault_manager.create_memory_scope,
        };
        let created_badge = vault_domain_badge(req.kind, req.memory_scope);
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.create_vault(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.vault_manager.create_busy = false;
                match res {
                    Ok(vault) => {
                        let root_path = vault.root_path.clone();
                        let display_name = vault.display_name.clone();
                        view.vault_manager.page = VaultManagerPage::Home;
                        view.vault_manager.error_message = None;
                        view.active_overlay = None;
                        view.request_open_vault(root_path, window, cx);
                        view.info_notice = Some(format!(
                            "已创建{created_badge}「{display_name}」并初始化 {VAULT_MARKER_DIR} 标记"
                        ));
                    }
                    Err(err) => {
                        view.vault_manager.error_message = Some(err.message);
                    }
                }
                cx.notify();
            });
        });
        self._vault_manage_task = Some(task);
    }

    pub(crate) fn remove_known_vault(
        &mut self,
        vault_id: VaultId,
        display_name: String,
        root_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vault_manager.menu_vault_id = None;
        self.vault_manager.error_message = None;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.remove_vault(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| match res {
                Ok(removed_id) => {
                    view.known_vaults.retain(|v| v.vault_id != removed_id);
                    let was_active = view.vault.as_ref().map(|v| v.vault_id) == Some(removed_id);
                    if view.user_config.last_vault_path.as_deref() == Some(root_path.as_str()) {
                        view.user_config.last_vault_path = None;
                        view.persist_user_config(cx);
                    }
                    if was_active {
                        view.clear_active_vault_state(window, cx);
                    }
                    view.info_notice = Some(format!(
                        "已从列表移除笔记库「{display_name}」（本地文件未被删除）"
                    ));
                    view.refresh_known_vaults(window, cx);
                    cx.notify();
                }
                Err(err) => {
                    view.vault_manager.error_message = Some(err.message);
                    cx.notify();
                }
            });
        });
        self._vault_manage_task = Some(task);
    }

    // ── Sidebar Bottom Vault Switcher Button & Popover ───────────────────────

    /// Renders the Obsidian-style vault selector footer pinned at the bottom of the left sidebar.
    pub(crate) fn render_sidebar_vault_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let active_name = self
            .vault
            .as_ref()
            .map(|v| v.display_name.clone())
            .unwrap_or_else(|| "选择笔记库".to_string());
        let tooltip_text = self.vault.as_ref().map_or_else(
            || "切换或管理本地笔记库".to_string(),
            |v| {
                format!(
                    "当前笔记库：{}（{}）· 点击切换",
                    v.display_name, v.root_path
                )
            },
        );
        let switcher_open = self.vault_switcher_open;
        let has_vault = self.vault.is_some();

        let trigger =
            HoverFill::new(
                "sidebar-vault-switcher-btn",
                div()
                    .id("sidebar-vault-switcher-btn")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .h(px(30.0))
                    .items_center()
                    .gap(px(7.0))
                    .px(px(8.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .when(switcher_open, |el| {
                        el.border_1().border_color(p.accent.opacity(0.45))
                    })
                    .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_vault_switcher(window, cx);
                    }))
                    .child(
                        sized_icon(WeftleafIcon::ChevronsUpDown, 15.0)
                            .text_color(if switcher_open { p.accent } else { p.icon }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(ui_rem(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if has_vault {
                                p.text_primary
                            } else {
                                p.text_secondary
                            })
                            .child(active_name),
                    ),
                if switcher_open {
                    p.selected_bg
                } else {
                    p.hover_bg.opacity(0.65)
                },
                if switcher_open {
                    p.selected_bg
                } else {
                    p.hover_bg
                },
            );

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(p.border)
            .child(trigger)
            .child(
                compact_icon_button("refresh-dir", WeftleafIcon::RefreshCw, "刷新文件树")
                    .disabled(!has_vault)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.refresh_file_tree(window, cx);
                        if let Some(vid) = view.vault.as_ref().map(|v| v.vault_id) {
                            view.load_vault_tags(vid, window, cx);
                        }
                    })),
            )
    }

    /// Renders the floating vault switcher popover anchored above the bottom of the left sidebar.
    pub(crate) fn render_vault_switcher_popover(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.vault_switcher_open || !self.sidebar_open {
            return None;
        }
        let p = self.palette;
        let vaults = effective_vault_list(&self.known_vaults, self.vault.as_ref());
        let active_id = self.vault.as_ref().map(|v| v.vault_id);

        let mut list = div()
            .id("vault-switcher-list")
            .flex()
            .flex_col()
            .gap(px(2.0))
            .max_h(px(240.0))
            .overflow_y_scroll()
            .p(px(6.0));

        if vaults.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child(if self.known_vaults_loading {
                        "正在读取笔记库列表…"
                    } else {
                        "暂无已添加的笔记库"
                    }),
            );
        } else {
            for (idx, vault) in vaults.iter().enumerate() {
                let is_active = active_id == Some(vault.vault_id);
                let available = vault.available;
                let path_for_click = vault.root_path.clone();
                let tip_path = vault.root_path.clone();
                let row_id = SharedString::from(format!("vault-switch-item-{idx}"));

                let row = div()
                    .id(row_id.clone())
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(radius::SM)
                    .text_size(ui_rem(13.0))
                    .when(available, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.vault_switcher_open = false;
                                if view.vault.as_ref().map(|v| v.root_path.as_str())
                                    != Some(path_for_click.as_str())
                                {
                                    view.request_open_vault(path_for_click.clone(), window, cx);
                                } else {
                                    cx.notify();
                                }
                            }))
                    })
                    .tooltip(move |window, cx| {
                        let label = if available {
                            tip_path.clone()
                        } else {
                            format!("目录不存在：{tip_path}")
                        };
                        Tooltip::new(label).build(window, cx)
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_weight(if is_active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if !available {
                                p.text_secondary.opacity(0.55)
                            } else {
                                p.text_primary
                            })
                            .child(vault.display_name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(radius::SM)
                            .bg(if vault.kind == VaultKind::Memory {
                                p.accent_soft
                            } else {
                                p.hover_bg
                            })
                            .text_size(ui_rem(10.0))
                            .text_color(if vault.kind == VaultKind::Memory {
                                p.accent
                            } else {
                                p.text_secondary
                            })
                            .child(vault_domain_badge(vault.kind, vault.memory_scope)),
                    )
                    .when(!available, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(ui_rem(10.5))
                                .text_color(p.status_warn)
                                .child("缺失"),
                        )
                    })
                    .when(is_active && available, |el| {
                        el.child(
                            sized_icon(WeftleafIcon::Check, 15.0)
                                .flex_none()
                                .text_color(p.accent),
                        )
                    });

                list = list.child(HoverFill::new(
                    row_id,
                    row,
                    transparent_black(),
                    if available {
                        p.hover_bg
                    } else {
                        transparent_black()
                    },
                ));
            }
        }

        let manage_row = HoverFill::new(
            "vault-switcher-manage-btn",
            div()
                .id("vault-switcher-manage-btn")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(radius::SM)
                .cursor_pointer()
                .text_size(ui_rem(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_primary)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.open_vault_manager(VaultManagerPage::Home, window, cx);
                }))
                .child(sized_icon(WeftleafIcon::Vault, 17.0).text_color(p.icon))
                .child("管理仓库…"),
            transparent_black(),
            p.hover_bg,
        );

        let card = div()
            .id("vault-switcher-popover-card")
            .w(px(SIDEBAR_WIDTH - 16.0))
            .bg(p.panel_bg)
            .border_1()
            .border_color(p.border)
            .rounded(radius::LG)
            .shadow(elevation::floating(&p))
            .flex()
            .flex_col()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .child(list)
            .child(div().h(px(1.0)).w_full().bg(p.border))
            .child(div().p(px(6.0)).child(manage_row));

        Some(
            div()
                .id("vault-switcher-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.close_vault_switcher(cx);
                }))
                .child(
                    div()
                        .absolute()
                        .left(px(RIBBON_WIDTH + 8.0))
                        .bottom(px(68.0))
                        .child(card)
                        .with_animation(
                            "vault-switcher-popover-enter",
                            motion::enter(),
                            |el, t| el.opacity(t).mb(px(-8.0 * (1.0 - t))),
                        ),
                )
                .into_any_element(),
        )
    }

    // ── Obsidian-Style Manage Vaults Modal ───────────────────────────────────

    pub(crate) fn render_vault_manager_modal_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inner_radius = radius::XL - px(1.0);
        let vaults = effective_vault_list(&self.known_vaults, self.vault.as_ref());
        let active_id = self.vault.as_ref().map(|v| v.vault_id);
        let page = self.vault_manager.page;

        let left_column =
            self.render_vault_manager_left_list(&vaults, active_id, inner_radius, p, cx);
        let right_body = match page {
            VaultManagerPage::Home => self.render_vault_manager_home(p, cx),
            VaultManagerPage::Create => self.render_vault_manager_create(p, cx),
        };
        let anim_key = match page {
            VaultManagerPage::Home => 0usize,
            VaultManagerPage::Create => 1usize,
        };

        let right_column = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.panel_bg)
            .rounded_tr(inner_radius)
            .rounded_br(inner_radius)
            .px(px(36.0))
            .pt(px(32.0))
            .pb(px(28.0))
            .child(
                div().absolute().top(px(12.0)).right(px(12.0)).child(
                    compact_icon_button(
                        "vault-manager-close-btn",
                        WeftleafIcon::Close,
                        "关闭 (Esc)",
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.close_active_overlay(window, cx);
                    })),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .mb(px(24.0))
                    .child(app_logo(56.0))
                    .child(
                        div()
                            .text_size(ui_rem(22.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text_primary)
                            .child("Weftleaf 笺织"),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child(format!("版本 {}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(
                div()
                    .id("vault-manager-right-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(div().w_full().child(right_body).with_animation(
                        ("vault-manager-page-swap", anim_key),
                        motion::swap(),
                        |el, t| el.opacity(t).mt(px(6.0 * (1.0 - t))),
                    )),
            );

        div()
            .id("vault-manager-modal-card")
            .flex()
            .flex_row()
            .w_full()
            .max_w(px(790.0))
            .h(px(540.0))
            .bg(p.panel_bg)
            .border_1()
            .border_color(p.border)
            .rounded(radius::XL)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .child(left_column)
            .child(right_column)
            .into_any_element()
    }

    fn render_vault_manager_left_list(
        &self,
        vaults: &[VaultSummary],
        active_id: Option<VaultId>,
        inner_radius: gpui_kit::Pixels,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let app_weak = cx.entity().downgrade();
        let mut list = div()
            .id("vault-manager-left-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(4.0))
            .overflow_y_scroll()
            .px(px(10.0))
            .pb(px(12.0));

        if vaults.is_empty() {
            list = list.child(
                div()
                    .px(px(12.0))
                    .py(px(20.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child(if self.known_vaults_loading {
                        "正在读取笔记库…"
                    } else {
                        "还没有已添加的本地笔记库。请在右侧新建或打开本地文件夹。"
                    }),
            );
        } else {
            for (idx, vault) in vaults.iter().enumerate() {
                let is_active = active_id == Some(vault.vault_id);
                let is_menu_open = self.vault_manager.menu_vault_id == Some(vault.vault_id);
                let available = vault.available;
                let vault_id = vault.vault_id;
                let root_path = vault.root_path.clone();
                let display_name = vault.display_name.clone();
                let click_path = root_path.clone();
                let ctx_path = root_path.clone();
                let ctx_name = display_name.clone();
                let tip = if available {
                    if vault.has_marker {
                        format!("{root_path}\n已包含 {VAULT_MARKER_DIR}/{VAULT_MANIFEST_FILE} 标记")
                    } else {
                        format!("{root_path}\n打开后将自动写入 {VAULT_MARKER_DIR} 标记")
                    }
                } else {
                    format!("目录不存在或已被移动：{root_path}")
                };

                let row_id = SharedString::from(format!("vm-vault-row-{idx}"));
                let menu_btn_id = SharedString::from(format!("vm-vault-menu-btn-{idx}"));
                let app_ctx = app_weak.clone();

                let card = div()
                    .id(row_id.clone())
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(9.0))
                    .rounded(radius::MD)
                    .when(is_active, |el| {
                        el.border_1().border_color(p.accent.opacity(0.32))
                    })
                    .when(available, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.vault_manager.menu_vault_id = None;
                                view.active_overlay = None;
                                if view.vault.as_ref().map(|v| v.root_path.as_str())
                                    != Some(click_path.as_str())
                                {
                                    view.request_open_vault(click_path.clone(), window, cx);
                                } else {
                                    cx.notify();
                                }
                            }))
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ui_rem(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if available {
                                                p.text_primary
                                            } else {
                                                p.text_secondary.opacity(0.6)
                                            })
                                            .child(display_name.clone()),
                                    )
                                    .when(is_active && available, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(radius::XS)
                                                .bg(p.accent.opacity(0.14))
                                                .text_size(ui_rem(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.accent)
                                                .child("当前"),
                                        )
                                    })
                                    .when(!available, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(radius::XS)
                                                .bg(p.status_warn.opacity(0.15))
                                                .text_size(ui_rem(10.0))
                                                .text_color(p.status_warn)
                                                .child("目录缺失"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(root_path.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("vm-vault-menu-wrap-{idx}")))
                            .flex_none()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                status_bar_icon_button(
                                    menu_btn_id,
                                    WeftleafIcon::EllipsisVertical,
                                    "仓库选项",
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        if view.vault_manager.menu_vault_id == Some(vault_id) {
                                            view.vault_manager.menu_vault_id = None;
                                        } else {
                                            view.vault_manager.menu_vault_id = Some(vault_id);
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    );

                let row_with_hover = HoverFill::new(
                    row_id,
                    card,
                    if is_active {
                        p.selected_bg
                    } else {
                        transparent_black()
                    },
                    if is_active { p.selected_bg } else { p.hover_bg },
                );

                let mut item_group = div()
                    .id(SharedString::from(format!("vm-vault-ctx-{idx}")))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(row_with_hover)
                    .context_menu(move |popup, _window, _cx| {
                        Self::build_vault_item_context_menu(
                            app_ctx.clone(),
                            vault_id,
                            ctx_name.clone(),
                            ctx_path.clone(),
                            available,
                            popup,
                        )
                    });

                if is_menu_open {
                    let reveal_path = root_path.clone();
                    let copy_path = root_path.clone();
                    let remove_name = display_name.clone();
                    let remove_path = root_path.clone();
                    item_group = item_group.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.0))
                            .mx(px(4.0))
                            .px(px(6.0))
                            .py(px(5.0))
                            .rounded(radius::SM)
                            .bg(p.panel_bg)
                            .border_1()
                            .border_color(p.border)
                            .when(available, |el| {
                                el.child(
                                    labeled_icon_button(
                                        SharedString::from(format!("vm-reveal-{idx}")),
                                        WeftleafIcon::FolderSearch,
                                        "定位",
                                        14.0,
                                        false,
                                    )
                                    .ghost()
                                    .xsmall()
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.reveal_path(Path::new(&reveal_path));
                                        },
                                    ),
                                )
                            })
                            .child(
                                labeled_icon_button(
                                    SharedString::from(format!("vm-copy-{idx}")),
                                    WeftleafIcon::Copy,
                                    "复制路径",
                                    14.0,
                                    false,
                                )
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_path.clone(),
                                        ));
                                        view.vault_manager.menu_vault_id = None;
                                        view.info_notice = Some("已复制笔记库路径".to_string());
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                labeled_icon_button(
                                    SharedString::from(format!("vm-remove-{idx}")),
                                    WeftleafIcon::Trash2,
                                    "移除",
                                    14.0,
                                    false,
                                )
                                .ghost()
                                .xsmall()
                                .text_color(p.status_err)
                                .tooltip("仅从列表中移除，不会删除本地文件")
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.remove_known_vault(
                                            vault_id,
                                            remove_name.clone(),
                                            remove_path.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    );
                }

                list = list.child(item_group);
            }
        }

        div()
            .flex()
            .flex_col()
            .w(px(262.0))
            .flex_none()
            .h_full()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .rounded_tl(inner_radius)
            .rounded_bl(inner_radius)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(16.0))
                    .pt(px(16.0))
                    .pb(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("本地笔记库"),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(p.hover_bg)
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(format!("{}", vaults.len())),
                            ),
                    )
                    .child(
                        status_bar_icon_button(
                            "vm-refresh-list",
                            WeftleafIcon::RefreshCw,
                            "刷新笔记库列表",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.refresh_known_vaults(window, cx);
                        })),
                    ),
            )
            .child(list)
            .into_any_element()
    }

    fn build_vault_item_context_menu(
        app: WeakEntity<Self>,
        vault_id: VaultId,
        display_name: String,
        root_path: String,
        available: bool,
        mut popup: PopupMenu,
    ) -> PopupMenu {
        if available {
            let app_open = app.clone();
            let path_open = root_path.clone();
            popup = popup.item(
                PopupMenuItem::new("打开此仓库")
                    .icon(sized_icon(WeftleafIcon::FolderOpen, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app_open.update(cx, |view, cx| {
                            view.active_overlay = None;
                            view.request_open_vault(path_open.clone(), window, cx);
                        });
                    }),
            );

            let path_reveal = root_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在系统资源管理器中显示")
                    .icon(sized_icon(WeftleafIcon::FolderSearch, 14.0))
                    .on_click(move |_, _, cx| {
                        cx.reveal_path(Path::new(&path_reveal));
                    }),
            );
        }

        let app_copy = app.clone();
        let path_copy = root_path.clone();
        popup = popup
            .item(
                PopupMenuItem::new("复制路径")
                    .icon(sized_icon(WeftleafIcon::Copy, 14.0))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path_copy.clone()));
                        let _ = app_copy.update(cx, |view, cx| {
                            view.info_notice = Some("已复制笔记库路径".to_string());
                            cx.notify();
                        });
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("从列表中移除")
                    .icon(sized_icon(WeftleafIcon::Trash2, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.remove_known_vault(
                                vault_id,
                                display_name.clone(),
                                root_path.clone(),
                                window,
                                cx,
                            );
                        });
                    }),
            );

        popup
    }

    fn render_vault_manager_home(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let card = div()
            .flex()
            .flex_col()
            .w_full()
            .bg(p.sidebar_bg)
            .border_1()
            .border_color(p.border)
            .rounded(radius::LG)
            .shadow(elevation::raised(&p))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .px(px(20.0))
                    .py(px(18.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui_rem(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("新建仓库"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("在指定文件夹下创建一个新的本地笔记库。"),
                            ),
                    )
                    .child(
                        Button::new("vm-go-create-btn")
                            .primary()
                            .w(px(88.0))
                            .label("创建")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.enter_create_vault_page(window, cx);
                            })),
                    ),
            )
            .child(div().mx(px(18.0)).h(px(1.0)).bg(p.border))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .px(px(20.0))
                    .py(px(18.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui_rem(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("打开本地仓库"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("将一个本地文件夹作为仓库在 Weftleaf 中打开。"),
                            ),
                    )
                    .child(
                        Button::new("vm-open-local-btn")
                            .outline()
                            .w(px(88.0))
                            .label("打开")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.prompt_open_vault(window, cx);
                            })),
                    ),
            );

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .w_full()
            .child(card)
            .child(
                div()
                    .px(px(4.0))
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "提示：选择或创建本地仓库时，会在该文件夹内自动建立 `{VAULT_MARKER_DIR}/{VAULT_MANIFEST_FILE}` 仓库标记；全文搜索索引仍存放在本机应用数据目录，不干扰笔记同步。"
                    )),
            );

        if let Some(err) = &self.vault_manager.error_message {
            col = col.child(self.render_vault_manager_error(err, p));
        }

        col.into_any_element()
    }

    fn render_vault_manager_create(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name_val = self
            .vault_manager
            .create_name_input
            .read(cx)
            .value()
            .to_string();
        let parent_dir = self.vault_manager.create_parent_dir.as_deref();
        let preview_path = parent_dir.and_then(|dir| preview_create_vault_path(dir, &name_val));
        let can_submit = !self.vault_manager.create_busy
            && !name_val.trim().is_empty()
            && parent_dir.is_some_and(|d| !d.trim().is_empty());

        let form_card = div()
            .flex()
            .flex_col()
            .w_full()
            .bg(p.sidebar_bg)
            .border_1()
            .border_color(p.border)
            .rounded(radius::LG)
            .shadow(elevation::raised(&p))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .px(px(20.0))
                    .py(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui_rem(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("仓库名称"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("给新仓库起一个名字"),
                            ),
                    )
                    .child(
                        div()
                            .w(px(200.0))
                            .flex_none()
                            .child(Input::new(&self.vault_manager.create_name_input)),
                    ),
            )
            .child(div().mx(px(18.0)).h(px(1.0)).bg(p.border))
            .child(
                div()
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
                            .gap(px(2.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui_rem(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("仓库类型"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child("笔记库与 AI 记忆库严格隔离；记忆库默认在统一托管目录自动维护"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Button::new("vm-kind-notes")
                                    .xsmall()
                                    .when(self.vault_manager.create_kind == VaultKind::Notes, |b| {
                                        b.primary()
                                    })
                                    .when(self.vault_manager.create_kind != VaultKind::Notes, |b| {
                                        b.outline()
                                    })
                                    .label("普通笔记库")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.vault_manager.create_kind = VaultKind::Notes;
                                        view.vault_manager.create_memory_scope = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("vm-kind-mem-project")
                                    .xsmall()
                                    .when(
                                        self.vault_manager.create_kind == VaultKind::Memory
                                            && self.vault_manager.create_memory_scope
                                                == Some(MemoryScope::Project),
                                        |b| b.primary(),
                                    )
                                    .when(
                                        !(self.vault_manager.create_kind == VaultKind::Memory
                                            && self.vault_manager.create_memory_scope
                                                == Some(MemoryScope::Project)),
                                        |b| b.outline(),
                                    )
                                    .label("项目记忆库")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.vault_manager.create_kind = VaultKind::Memory;
                                        view.vault_manager.create_memory_scope =
                                            Some(MemoryScope::Project);
                                        if let Some(dir) = view.default_parent_dir_for_create_kind(
                                            VaultKind::Memory,
                                            Some(MemoryScope::Project),
                                        ) {
                                            view.vault_manager.create_parent_dir = Some(dir);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("vm-kind-mem-global")
                                    .xsmall()
                                    .when(
                                        self.vault_manager.create_kind == VaultKind::Memory
                                            && self.vault_manager.create_memory_scope
                                                == Some(MemoryScope::Global),
                                        |b| b.primary(),
                                    )
                                    .when(
                                        !(self.vault_manager.create_kind == VaultKind::Memory
                                            && self.vault_manager.create_memory_scope
                                                == Some(MemoryScope::Global)),
                                        |b| b.outline(),
                                    )
                                    .label("全局记忆库")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.vault_manager.create_kind = VaultKind::Memory;
                                        view.vault_manager.create_memory_scope =
                                            Some(MemoryScope::Global);
                                        if let Some(dir) = view.default_parent_dir_for_create_kind(
                                            VaultKind::Memory,
                                            Some(MemoryScope::Global),
                                        ) {
                                            view.vault_manager.create_parent_dir = Some(dir);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(div().mx(px(18.0)).h(px(1.0)).bg(p.border))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .px(px(20.0))
                    .py(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui_rem(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("仓库位置"),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_rem(12.0))
                                    .text_color(if parent_dir.is_some() {
                                        p.text_primary
                                    } else {
                                        p.text_secondary
                                    })
                                    .child(
                                        parent_dir.unwrap_or("指定新仓库的存放位置。").to_string(),
                                    ),
                            ),
                    )
                    .child(
                        Button::new("vm-browse-parent-btn")
                            .outline()
                            .w(px(88.0))
                            .label("浏览")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.prompt_create_vault_parent_dir(window, cx);
                            })),
                    ),
            );

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .child(
                div().flex().flex_row().items_center().child(
                    labeled_icon_button(
                        "vm-create-back-btn",
                        WeftleafIcon::ChevronLeft,
                        "返回",
                        15.0,
                        false,
                    )
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.back_to_vault_manager_home(window, cx);
                    })),
                ),
            )
            .child(
                div()
                    .text_size(ui_rem(15.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.text_primary)
                    .child("创建本地仓库"),
            )
            .child(form_card);

        if let Some(target) = preview_path {
            col = col.child(
                div()
                    .px(px(4.0))
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "将创建目录：{target}（自动初始化 {VAULT_MARKER_DIR} 标记）"
                    )),
            );
        }

        if let Some(err) = &self.vault_manager.error_message {
            col = col.child(self.render_vault_manager_error(err, p));
        }

        col.child(
            div().flex().flex_row().justify_center().pt(px(6.0)).child(
                Button::new("vm-submit-create-btn")
                    .primary()
                    .w(px(110.0))
                    .label("创建")
                    .loading(self.vault_manager.create_busy)
                    .disabled(!can_submit)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.submit_create_vault(window, cx);
                    })),
            ),
        )
        .into_any_element()
    }

    fn render_vault_manager_error(&self, message: &str, p: WeftleafPalette) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded(radius::SM)
            .bg(p.status_err.opacity(0.10))
            .border_1()
            .border_color(p.status_err.opacity(0.35))
            .child(sized_icon(WeftleafIcon::TriangleAlert, 15.0).text_color(p.status_err))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui_rem(12.0))
                    .text_color(p.status_err)
                    .child(message.to_string()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_core::VaultStatus;

    #[test]
    fn preview_create_vault_path_trims_and_rejects_empty() {
        assert_eq!(preview_create_vault_path("", "notes"), None);
        assert_eq!(preview_create_vault_path("E:\\notes", "   "), None);
        let preview = preview_create_vault_path("E:\\notes", " 新仓库 ").unwrap();
        assert!(preview.ends_with("新仓库"));
        assert!(preview.starts_with("E:\\notes"));
    }

    #[test]
    fn effective_vault_list_includes_active_vault_without_duplicates() {
        let v1 = VaultSummary {
            vault_id: VaultId::new(),
            root_path: "E:\\a".to_string(),
            display_name: "A".to_string(),
            available: true,
            has_marker: true,
            kind: VaultKind::Notes,
            memory_scope: None,
            status: VaultStatus::Active,
        };
        let v2 = VaultSummary {
            vault_id: VaultId::new(),
            root_path: "E:\\b".to_string(),
            display_name: "B".to_string(),
            available: true,
            has_marker: true,
            kind: VaultKind::Memory,
            memory_scope: Some(MemoryScope::Project),
            status: VaultStatus::Active,
        };

        let merged = effective_vault_list(std::slice::from_ref(&v1), Some(&v2));
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].vault_id, v2.vault_id);

        let deduped = effective_vault_list(&[v1.clone(), v2.clone()], Some(&v2));
        assert_eq!(deduped.len(), 2);
    }
}
