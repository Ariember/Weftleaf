//! Desktop dual-domain (`Notes` / `Memory`) workspace switcher, streamlined Memory editor bar,
//! and Memory Workspace sidebar views (`记忆` / `最近变更` / `回收站`).
//!
//! Keeps human intervention friction-free:
//! - Browse and edit Markdown directly without approval queues or rule-activation ceremonies.
//! - Toggle explicit AI protection lock (`protected`), move entries cleanly between Global and
//!   Project layers while preserving ID & history, roll back snapshots, undo recent AI/human
//!   activities in one click, and restore or purge items in Trash.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use weftleaf_core::{
    ActivityId, EnsureMemoryPartitionRequest, ListMemoryEntriesRequest, MemoryActivityEntry,
    MemoryAuthorKind, MemoryEntryDetail, MemoryEntrySummary, MemoryId, MemoryScope,
    MoveMemoryRequest, ProjectId, ProjectSummary, RollbackMemoryRequest, SetMemoryProtectedRequest,
    SnapshotId, SourceId, VaultId, VaultKind,
};

use crate::ai_bindings_ui::format_relative_time_zh;
use crate::icons::{WeftleafIcon, labeled_icon_button};
use crate::theme::{radius, ui_rem};
use crate::vault_manager::VaultManagerPage;
use crate::view_models::EditorSession;
use crate::views::WeftleafApp;

/// Top-level workspace domain selected in the leftmost ribbon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceDomain {
    #[default]
    Notes,
    Memory,
}

impl WorkspaceDomain {
    pub fn vault_kind(self) -> VaultKind {
        match self {
            Self::Notes => VaultKind::Notes,
            Self::Memory => VaultKind::Memory,
        }
    }
}

/// Active sub-view in the Memory Workspace left sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemorySidebarView {
    #[default]
    Entries,
    RecentChanges,
    Trash,
}

/// UI state owned by [`WeftleafApp`] for the streamlined Memory Workspace.
pub struct MemoryGovernanceState {
    pub active_detail: Option<MemoryEntryDetail>,
    pub sidebar_view: MemorySidebarView,
    pub activities: Vec<MemoryActivityEntry>,
    pub trashed_entries: Vec<MemoryEntrySummary>,
    pub projects: Vec<ProjectSummary>,
    pub move_picker_open: bool,
    pub loading: bool,
    pub action_busy: bool,
}

impl MemoryGovernanceState {
    pub fn new(_window: &mut Window, _cx: &mut Context<WeftleafApp>) -> Self {
        Self {
            active_detail: None,
            sidebar_view: MemorySidebarView::Entries,
            activities: Vec::new(),
            trashed_entries: Vec::new(),
            projects: Vec::new(),
            move_picker_open: false,
            loading: false,
            action_busy: false,
        }
    }

    pub fn clear(&mut self) {
        self.active_detail = None;
        self.move_picker_open = false;
        self.loading = false;
        self.action_busy = false;
    }
}

/// Formats a compact Chinese domain badge label for a vault.
pub fn vault_domain_badge(kind: VaultKind, scope: Option<MemoryScope>) -> &'static str {
    match (kind, scope) {
        (VaultKind::Notes, _) => "笔记库",
        (VaultKind::Memory, Some(MemoryScope::Global)) => "全局记忆",
        (VaultKind::Memory, Some(MemoryScope::Project)) => "项目记忆",
        (VaultKind::Memory, None) => "记忆库",
    }
}

impl WeftleafApp {
    /// Switches the leftmost top domain between `Notes` and `Memory`.
    pub(crate) fn switch_workspace_domain(
        &mut self,
        domain: WorkspaceDomain,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace_domain = domain;
        if domain == WorkspaceDomain::Memory {
            self.refresh_memory_workspace_lists(cx);
        }
        let current_matches = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == domain.vault_kind());
        if current_matches {
            cx.notify();
            return;
        }

        let target_opt = match domain {
            WorkspaceDomain::Notes => self
                .known_vaults
                .iter()
                .find(|v| v.available && v.kind == VaultKind::Notes)
                .cloned(),
            WorkspaceDomain::Memory => self
                .known_vaults
                .iter()
                .find(|v| {
                    v.available
                        && v.kind == VaultKind::Memory
                        && v.memory_scope == Some(MemoryScope::Global)
                })
                .or_else(|| {
                    self.known_vaults
                        .iter()
                        .find(|v| v.available && v.kind == VaultKind::Memory)
                })
                .cloned(),
        };
        if let Some(target) = target_opt {
            self.request_open_vault(target.root_path, window, cx);
            return;
        }

        if domain == WorkspaceDomain::Memory {
            let client = self.service_client.clone();
            self.info_notice = Some("正在初始化统一记忆库（全局分区）…".to_string());
            let task = cx.spawn_in(window, async move |this, cx| {
                let res = client
                    .ensure_memory_partition(EnsureMemoryPartitionRequest {
                        scope: MemoryScope::Global,
                        name: None,
                    })
                    .await;
                let _ = this.update_in(cx, |view, window, cx| {
                    match res {
                        Ok(vault) => {
                            let root = vault.root_path.clone();
                            view.refresh_known_vaults(window, cx);
                            if view.workspace_domain == WorkspaceDomain::Memory {
                                view.request_open_vault(root, window, cx);
                                view.info_notice = Some("已打开全局记忆分区".to_string());
                            }
                        }
                        Err(err) => {
                            view.info_notice = None;
                            view.banner_error = Some(err);
                        }
                    }
                    cx.notify();
                });
            });
            self._memory_task = Some(task);
            cx.notify();
            return;
        }

        self.open_vault_manager(VaultManagerPage::Home, window, cx);
        self.info_notice = Some("当前尚未注册本地笔记库，可在此新建或打开目录".to_string());
        cx.notify();
    }

    pub(crate) fn set_memory_sidebar_view(
        &mut self,
        next: MemorySidebarView,
        cx: &mut Context<Self>,
    ) {
        self.memory_gov.sidebar_view = next;
        if next != MemorySidebarView::Entries {
            self.refresh_memory_workspace_lists(cx);
        }
        cx.notify();
    }

    pub(crate) fn refresh_memory_workspace_lists(&mut self, cx: &mut Context<Self>) {
        let client = self.service_client.clone();
        let task = cx.spawn(async move |this, cx| {
            let acts = client.list_memory_activities(None, 50).await;
            let trashed = client
                .list_memory_entries(ListMemoryEntriesRequest {
                    vault_id: None,
                    scope: None,
                    include_trashed: true,
                    only_trashed: true,
                    query: None,
                    limit: Some(200),
                })
                .await;
            let projects = client.list_projects().await;
            let _ = this.update(cx, |view, cx| {
                if let Ok(a) = acts {
                    view.memory_gov.activities = a;
                }
                if let Ok(t) = trashed {
                    view.memory_gov.trashed_entries = t;
                }
                if let Ok(p) = projects {
                    view.memory_gov.projects = p;
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    /// Refreshes metadata for the active Memory vault document.
    pub(crate) fn refresh_active_memory_detail(
        &mut self,
        vault_id: VaultId,
        source_id: SourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.vault_id == vault_id && v.kind == VaultKind::Memory);
        if !is_memory_vault {
            self.memory_gov.clear();
            return;
        }

        self.latest_memory_seq = self.latest_memory_seq.saturating_add(1);
        let seq = self.latest_memory_seq;
        self.memory_gov.loading = true;
        self.memory_gov.move_picker_open = false;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.get_memory_entry(vault_id, source_id).await;
            let projects_res = client.list_projects().await;
            let _ = this.update_in(cx, |view, _window, cx| {
                if view.latest_memory_seq != seq {
                    return;
                }
                if view.session.as_ref().map(|s| s.source_id) != Some(source_id) {
                    return;
                }
                view.memory_gov.loading = false;
                if let Ok(detail) = res {
                    view.memory_gov.active_detail = detail;
                }
                if let Ok(projects) = projects_res {
                    view.memory_gov.projects = projects;
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    fn toggle_active_memory_protected(
        &mut self,
        protected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.as_ref() else {
            return;
        };
        let memory_id = detail.entry.memory_id;
        let vault_id = detail.entry.vault_id;
        let source_id = detail.entry.source_id;
        self.memory_gov.action_busy = true;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .set_memory_protected(SetMemoryProtectedRequest {
                    memory_id,
                    protected,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(entry) => {
                        view.info_notice = Some(if entry.protected {
                            "已开启保护：外部 AI 仅可读，不可修改或删除".to_string()
                        } else {
                            "已解除保护：外部 AI 可在读到新版后自主维护".to_string()
                        });
                        view.refresh_active_memory_detail(vault_id, source_id, window, cx);
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    fn move_active_memory(
        &mut self,
        target_scope: MemoryScope,
        target_project_id: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.as_ref() else {
            return;
        };
        let memory_id = detail.entry.memory_id;
        let title = detail.entry.title.clone();
        self.memory_gov.action_busy = true;
        self.memory_gov.move_picker_open = false;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .move_memory(MoveMemoryRequest {
                    memory_id,
                    target_scope,
                    target_project_id,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(resp) => {
                        let target_label = match resp.entry.scope {
                            MemoryScope::Global => "全局记忆".to_string(),
                            MemoryScope::Project => resp
                                .entry
                                .project_name
                                .clone()
                                .unwrap_or_else(|| "项目记忆".to_string()),
                        };
                        view.info_notice = Some(format!(
                            "已将〈{title}〉移至 {target_label}（ID {} 与历史保持不变）",
                            resp.entry.short_id
                        ));
                        view.session = None;
                        view.memory_gov.clear();
                        view.refresh_known_vaults(window, cx);
                        view.refresh_memory_workspace_lists(cx);
                        if let Some(vault) = view.vault.clone() {
                            view.request_open_vault(vault.root_path, window, cx);
                        }
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    fn trash_active_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.memory_gov.active_detail.as_ref() else {
            return;
        };
        let memory_id = detail.entry.memory_id;
        let title = detail.entry.title.clone();
        self.memory_gov.action_busy = true;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.trash_memory(memory_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(_) => {
                        view.info_notice =
                            Some(format!("已将〈{title}〉移入回收站，可在侧栏「回收站」恢复"));
                        view.session = None;
                        view.memory_gov.clear();
                        view.refresh_memory_workspace_lists(cx);
                        if let Some(vault) = view.vault.clone() {
                            view.request_open_vault(vault.root_path, window, cx);
                        }
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    fn rollback_active_memory(
        &mut self,
        snapshot_id: SnapshotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.as_ref() else {
            return;
        };
        let memory_id = detail.entry.memory_id;
        let rel_path = detail.entry.relative_path.clone();
        self.memory_gov.action_busy = true;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .rollback_memory(RollbackMemoryRequest {
                    memory_id,
                    snapshot_id,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(_) => {
                        view.info_notice = Some("已回滚到上一版本快照".to_string());
                        view.open_document_now(rel_path, None, false, window, cx);
                        view.refresh_memory_workspace_lists(cx);
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    fn undo_activity_from_sidebar(
        &mut self,
        activity_id: ActivityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.memory_gov.action_busy {
            return;
        }
        self.memory_gov.action_busy = true;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.undo_memory_activity(activity_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(resp) => {
                        view.info_notice = Some(resp.summary_zh);
                        view.refresh_memory_workspace_lists(cx);
                        if let Some(vault) = view.vault.clone() {
                            view.request_open_vault(vault.root_path, window, cx);
                        }
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    fn restore_trashed_memory_from_sidebar(
        &mut self,
        memory_id: MemoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.memory_gov.action_busy {
            return;
        }
        self.memory_gov.action_busy = true;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.restore_memory(memory_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(entry) => {
                        view.info_notice = Some(format!("已恢复记忆〈{}〉", entry.title));
                        view.refresh_memory_workspace_lists(cx);
                        if let Some(vault) = view.vault.clone() {
                            view.request_open_vault(vault.root_path, window, cx);
                        }
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    fn purge_trashed_memory_from_sidebar(&mut self, memory_id: MemoryId, cx: &mut Context<Self>) {
        if self.memory_gov.action_busy {
            return;
        }
        self.memory_gov.action_busy = true;
        let client = self.service_client.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = client.purge_memory(memory_id).await;
            let _ = this.update(cx, |view, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(()) => {
                        view.info_notice = Some("已彻底清除该回收站记忆".to_string());
                        view.refresh_memory_workspace_lists(cx);
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
        cx.notify();
    }

    // ── Sidebar Memory Sub-Navigation (记忆 / 最近变更 / 回收站) ─────────────

    pub(crate) fn render_memory_sidebar_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette;
        let active = self.memory_gov.sidebar_view;
        let trash_count = self.memory_gov.trashed_entries.len();

        let tabs = [
            (MemorySidebarView::Entries, "记忆".to_string()),
            (MemorySidebarView::RecentChanges, "最近变更".to_string()),
            (
                MemorySidebarView::Trash,
                if trash_count > 0 {
                    format!("回收站 ({trash_count})")
                } else {
                    "回收站".to_string()
                },
            ),
        ];

        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .p(px(2.0))
            .rounded(radius::SM)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle);

        for (idx, (view_kind, label)) in tabs.into_iter().enumerate() {
            let is_active = active == view_kind;
            bar = bar.child(
                div()
                    .id(("mem-sb-tab", idx))
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(ui_rem(11.5))
                    .font_weight(if is_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if is_active { p.accent_soft } else { p.surface })
                    .text_color(if is_active {
                        p.accent
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.set_memory_sidebar_view(view_kind, cx);
                    }))
                    .child(label),
            );
        }

        bar.into_any_element()
    }

    pub(crate) fn render_memory_sidebar_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette;
        let mut container = div()
            .id("memory-sidebar-panel-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(6.0))
            .overflow_y_scroll();

        match self.memory_gov.sidebar_view {
            MemorySidebarView::Entries => {}
            MemorySidebarView::RecentChanges => {
                if self.memory_gov.activities.is_empty() {
                    container = container.child(
                        div()
                            .px(px(8.0))
                            .py(px(14.0))
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child("暂无变更记录。外部 AI 或你在工作区修改记忆后，会在此按时间线展示并支持一键撤销。"),
                    );
                } else {
                    for (idx, act) in self.memory_gov.activities.iter().enumerate() {
                        let aid = act.activity_id;
                        let when = format_relative_time_zh(act.created_at_ms);
                        container = container.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .px(px(8.0))
                                .py(px(8.0))
                                .rounded(radius::SM)
                                .bg(p.surface)
                                .border_1()
                                .border_color(p.border_subtle)
                                .child(
                                    div()
                                        .text_size(ui_rem(12.0))
                                        .text_color(p.text_primary)
                                        .child(act.summary_zh.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(ui_rem(11.0))
                                                .text_color(p.text_secondary)
                                                .child(format!("{} · {when}", act.short_id)),
                                        )
                                        .when(act.can_undo, |el| {
                                            el.child(
                                                Button::new(("undo-act-btn", idx))
                                                    .xsmall()
                                                    .outline()
                                                    .disabled(self.memory_gov.action_busy)
                                                    .label("撤销")
                                                    .on_click(cx.listener(
                                                        move |view, _, window, cx| {
                                                            view.undo_activity_from_sidebar(
                                                                aid, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(act.undone_at_ms.is_some(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(ui_rem(10.5))
                                                    .text_color(p.text_secondary)
                                                    .child("已撤销"),
                                            )
                                        }),
                                ),
                        );
                    }
                }
            }
            MemorySidebarView::Trash => {
                if self.memory_gov.trashed_entries.is_empty() {
                    container = container.child(
                        div()
                            .px(px(8.0))
                            .py(px(14.0))
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child("回收站为空。被 AI 遗忘或手动删除的记忆会先暂存这里。"),
                    );
                } else {
                    for (idx, item) in self.memory_gov.trashed_entries.iter().enumerate() {
                        let mid = item.memory_id;
                        let scope_tag = match item.scope {
                            MemoryScope::Global => "全局记忆".to_string(),
                            MemoryScope::Project => item
                                .project_name
                                .clone()
                                .unwrap_or_else(|| "项目记忆".to_string()),
                        };
                        container = container.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .px(px(8.0))
                                .py(px(8.0))
                                .rounded(radius::SM)
                                .bg(p.surface)
                                .border_1()
                                .border_color(p.border_subtle)
                                .child(
                                    div()
                                        .text_size(ui_rem(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(item.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(ui_rem(11.0))
                                        .text_color(p.text_secondary)
                                        .child(format!("{scope_tag} · {}", item.short_id)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .pt(px(2.0))
                                        .child(
                                            Button::new(("restore-trash-btn", idx))
                                                .xsmall()
                                                .outline()
                                                .disabled(self.memory_gov.action_busy)
                                                .label("恢复")
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        view.restore_trashed_memory_from_sidebar(
                                                            mid, window, cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new(("purge-trash-btn", idx))
                                                .xsmall()
                                                .ghost()
                                                .disabled(self.memory_gov.action_busy)
                                                .label("彻底删除")
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.purge_trashed_memory_from_sidebar(mid, cx);
                                                })),
                                        ),
                                ),
                        );
                    }
                }
            }
        }

        container.into_any_element()
    }

    // ── Streamlined Editor Top Bar (Zero Approval / Hard-Rule Ceremony) ──────

    pub(crate) fn render_memory_governance_bar(
        &self,
        session: &EditorSession,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let vault = self.vault.as_ref()?;
        if vault.kind != VaultKind::Memory {
            return None;
        }
        let p = self.palette;
        let detail = self.memory_gov.active_detail.as_ref();
        let busy = self.memory_gov.action_busy || session.dirty;

        let scope_label = match (
            vault.memory_scope,
            detail.and_then(|d| d.entry.project_name.as_deref()),
        ) {
            (Some(MemoryScope::Global), _) => "全局记忆".to_string(),
            (Some(MemoryScope::Project), Some(name)) => format!("项目 · {name}"),
            (Some(MemoryScope::Project), None) => format!("项目 · {}", vault.display_name),
            (None, _) => "记忆库".to_string(),
        };

        let mut bar = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .w_full()
            .px(px(12.0))
            .py(px(7.0))
            .bg(p.sidebar_bg)
            .border_1()
            .border_color(p.border_subtle)
            .rounded(radius::MD);

        let mut left = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .child(
                div()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(radius::SM)
                    .bg(p.accent_soft)
                    .text_size(ui_rem(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent)
                    .child(scope_label),
            );

        if let Some(d) = detail {
            let who = match d.entry.author_kind {
                MemoryAuthorKind::Human => "你".to_string(),
                MemoryAuthorKind::AiClient => d
                    .entry
                    .source_client_name
                    .clone()
                    .unwrap_or_else(|| "AI".to_string()),
            };
            left = left.child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "{} · 由 {who} 更新于 {}",
                        d.entry.short_id,
                        format_relative_time_zh(d.entry.updated_at_ms)
                    )),
            );
            if let Some(ref warn) = d.secret_warning {
                left = left.child(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(radius::SM)
                        .bg(p.status_err_bg)
                        .text_size(ui_rem(11.0))
                        .text_color(p.status_err)
                        .child(warn.clone()),
                );
            }
        }

        let mut right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .flex_none();

        if let Some(d) = detail {
            // Explicit protection toggle (opt-in lock against AI edits/deletes)
            let is_protected = d.entry.protected;
            right = right.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(if is_protected {
                                p.accent
                            } else {
                                p.text_secondary
                            })
                            .child(if is_protected {
                                "已保护（禁止 AI 修改）"
                            } else {
                                "保护"
                            }),
                    )
                    .child(
                        Switch::new("mem-protect-switch")
                            .checked(is_protected)
                            .disabled(busy)
                            .on_click(cx.listener(|view, checked, window, cx| {
                                view.toggle_active_memory_protected(*checked, window, cx);
                            })),
                    ),
            );

            // Bidirectional move between Global and Project
            if d.entry.scope == MemoryScope::Project {
                right = right.child(
                    labeled_icon_button(
                        "mem-move-global-btn",
                        WeftleafIcon::FolderMove,
                        "移至全局",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.move_active_memory(MemoryScope::Global, None, window, cx);
                    })),
                );
            } else if !self.memory_gov.projects.is_empty() {
                right = right.child(
                    labeled_icon_button(
                        "mem-move-project-btn",
                        WeftleafIcon::FolderMove,
                        "移至项目…",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.memory_gov.move_picker_open = !view.memory_gov.move_picker_open;
                        cx.notify();
                    })),
                );
            }

            if let Some(latest_snap) = d.snapshots.first() {
                let snap_id = latest_snap.snapshot_id;
                let label = format!("回滚 ({})", d.snapshots.len());
                right = right.child(
                    labeled_icon_button(
                        "mem-rollback-btn",
                        WeftleafIcon::RotateCcw,
                        label,
                        14.0,
                        false,
                    )
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.rollback_active_memory(snap_id, window, cx);
                    })),
                );
            }

            right = right.child(
                labeled_icon_button(
                    "mem-trash-btn",
                    WeftleafIcon::Trash2,
                    "移入回收站",
                    14.0,
                    false,
                )
                .xsmall()
                .ghost()
                .disabled(busy)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.trash_active_memory(window, cx);
                })),
            );
        }

        right = right.child(
            labeled_icon_button(
                "mem-ai-settings-btn",
                WeftleafIcon::SquareTerminal,
                "AI 设置",
                14.0,
                false,
            )
            .xsmall()
            .ghost()
            .on_click(cx.listener(|view, _, window, cx| {
                view.open_settings_ai_bindings(window, cx);
            })),
        );

        bar = bar.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .w_full()
                .child(left)
                .child(right),
        );

        if self.memory_gov.move_picker_open && !self.memory_gov.projects.is_empty() {
            let mut picker = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .pt(px(4.0))
                .border_t_1()
                .border_color(p.border_subtle)
                .child(
                    div()
                        .text_size(ui_rem(11.5))
                        .text_color(p.text_secondary)
                        .child("选择目标项目："),
                );
            for (idx, proj) in self.memory_gov.projects.iter().enumerate() {
                let pid = proj.project_id;
                picker = picker.child(
                    Button::new(("pick-move-proj", idx))
                        .xsmall()
                        .outline()
                        .disabled(busy)
                        .label(proj.name.clone())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.move_active_memory(MemoryScope::Project, Some(pid), window, cx);
                        })),
                );
            }
            bar = bar.child(picker);
        }

        Some(bar.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_and_badges_map_cleanly() {
        assert_eq!(WorkspaceDomain::Notes.vault_kind(), VaultKind::Notes);
        assert_eq!(WorkspaceDomain::Memory.vault_kind(), VaultKind::Memory);
        assert_eq!(vault_domain_badge(VaultKind::Notes, None), "笔记库");
        assert_eq!(
            vault_domain_badge(VaultKind::Memory, Some(MemoryScope::Global)),
            "全局记忆"
        );
        assert_eq!(
            vault_domain_badge(VaultKind::Memory, Some(MemoryScope::Project)),
            "项目记忆"
        );
    }
}
