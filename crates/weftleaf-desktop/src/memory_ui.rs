//! Desktop dual-domain (`Notes` / `Memory`) workspace switcher & Memory Governance Bar (S3 / Phase 1).
//!
//! Keeps memory governance strictly mediated through `weftleafd` IPC with exact BLAKE3 revision
//! checks and sequence-guarded async updates (dropping stale responses on fast tab/doc switching).

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    Styled as _, Subscription, Window, div, px,
};
use weftleaf_core::{
    ActivateRuleRequest, DeactivateRuleRequest, EnsureManagedMemoryVaultRequest, MemoryEntryDetail,
    MemoryScope, MemoryTrustState, PromoteMemoryToGlobalRequest, ReviewMemoryAction,
    ReviewMemoryRequest, RollbackMemoryRequest, RuleId, SnapshotId, SourceId, VaultId, VaultKind,
};

use crate::icons::{WeftleafIcon, labeled_icon_button};
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::vault_manager::VaultManagerPage;
use crate::view_models::EditorSession;
use crate::views::WeftleafApp;

/// Top-level workspace domain selected in the leftmost ribbon (ADR-010).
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

/// UI state owned by [`WeftleafApp`] for the inline Memory Governance Bar.
pub struct MemoryGovernanceState {
    pub active_detail: Option<MemoryEntryDetail>,
    pub loading: bool,
    pub action_busy: bool,
    pub rule_scope_editor_open: bool,
    pub rule_scope_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl MemoryGovernanceState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let rule_scope_input = cx.new(|cx| {
            let mut input =
                InputState::new(window, cx).placeholder("规则作用域（如 * 或 crates/**/*.rs）");
            input.set_value("*", window, cx);
            input
        });
        let sub = cx.subscribe_in(
            &rule_scope_input,
            window,
            |view, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. })
                    && view.memory_gov.rule_scope_editor_open
                {
                    view.activate_active_memory_rule(window, cx);
                }
            },
        );
        Self {
            active_detail: None,
            loading: false,
            action_busy: false,
            rule_scope_editor_open: false,
            rule_scope_input,
            _subscriptions: vec![sub],
        }
    }

    pub fn clear(&mut self) {
        self.active_detail = None;
        self.loading = false;
        self.action_busy = false;
        self.rule_scope_editor_open = false;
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
    /// Returns the effective unified root directory for auto-managed AI memory vaults
    /// (`UserConfig::memory_root_dir` when set, otherwise `<profile_dir>/memories`).
    pub(crate) fn effective_managed_memory_root(&self) -> PathBuf {
        if let Some(custom) = self
            .user_config
            .memory_root_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            PathBuf::from(custom)
        } else {
            self.service_client.profile_dir().join("memories")
        }
    }

    /// Switches the leftmost top domain between `Notes` and `Memory` (ADR-010).
    pub(crate) fn switch_workspace_domain(
        &mut self,
        domain: WorkspaceDomain,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace_domain = domain;
        let current_matches = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == domain.vault_kind());
        if current_matches {
            cx.notify();
            return;
        }

        // Switch to the most recent available vault in the target domain if one exists.
        if let Some(target) = self
            .known_vaults
            .iter()
            .find(|v| v.available && v.kind == domain.vault_kind())
            .cloned()
        {
            self.request_open_vault(target.root_path, window, cx);
            return;
        }

        // For the Memory domain, auto-initialize & open the unified managed Global memory vault
        // instead of forcing the user to manually pick a folder first.
        if domain == WorkspaceDomain::Memory {
            self.banner_error = None;
            self.info_notice = Some("正在统一托管目录自动初始化全局记忆库…".to_string());
            cx.notify();

            let client = self.service_client.clone();
            let task = cx.spawn_in(window, async move |this, cx| {
                let res = client
                    .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
                        scope: MemoryScope::Global,
                        name: None,
                    })
                    .await;
                let _ = this.update_in(cx, |view, window, cx| match res {
                    Ok(vault) => {
                        let root_path = vault.root_path.clone();
                        view.refresh_known_vaults(window, cx);
                        if view.workspace_domain == WorkspaceDomain::Memory {
                            view.request_open_vault(root_path.clone(), window, cx);
                            view.info_notice =
                                Some(format!("已自动初始化并打开统一托管全局记忆库：{root_path}"));
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        view.info_notice = None;
                        view.banner_error = Some(err);
                        cx.notify();
                    }
                });
            });
            self._vault_manage_task = Some(task);
            return;
        }

        // For the Notes domain, open Vault Manager so the user can open or create a notes folder.
        self.vault_manager.create_kind = VaultKind::Notes;
        self.vault_manager.create_memory_scope = None;
        self.open_vault_manager(VaultManagerPage::Home, window, cx);
        self.info_notice = Some("当前尚未注册普通笔记库，可在此新建或打开目录".to_string());
        cx.notify();
    }

    /// Refreshes memory governance metadata for the active Memory vault document.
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
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.get_memory_entry(vault_id, source_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.latest_memory_seq != seq {
                    return;
                }
                if view.session.as_ref().map(|s| s.source_id) != Some(source_id) {
                    return;
                }
                view.memory_gov.loading = false;
                if let Ok(detail) = res {
                    if let Some(ref d) = detail
                        && let Some(ref rb) = d.rule_binding
                    {
                        let pat = rb.scope_pattern.clone();
                        view.memory_gov.rule_scope_input.update(cx, |input, cx| {
                            input.set_value(pat, window, cx);
                        });
                    }
                    view.memory_gov.active_detail = detail;
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    pub(crate) fn review_active_memory(
        &mut self,
        action: ReviewMemoryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.clone() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if session.dirty {
            self.info_notice = Some("请等待实时保存完成后再执行记忆审阅操作".to_string());
            cx.notify();
            return;
        }
        let vault_id = session.vault_id;
        let source_id = session.source_id;
        let expected_revision = detail
            .live_revision
            .unwrap_or_else(|| session.base_revision.clone());
        let memory_id = detail.entry.memory_id;

        self.memory_gov.action_busy = true;
        self.banner_error = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .review_memory(ReviewMemoryRequest {
                    memory_id,
                    expected_revision,
                    action,
                    superseded_by: None,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(entry) => {
                        view.info_notice =
                            Some(format!("已更新记忆状态：{}", entry.trust_state.label_zh()));
                        view.refresh_active_memory_detail(vault_id, source_id, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    pub(crate) fn activate_active_memory_rule(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.clone() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if session.dirty {
            self.info_notice = Some("请等待实时保存完成后再升格为硬规范".to_string());
            cx.notify();
            return;
        }
        let scope_pattern = self
            .memory_gov
            .rule_scope_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let scope_pattern = if scope_pattern.is_empty() {
            "*".to_string()
        } else {
            scope_pattern
        };
        let vault_id = session.vault_id;
        let source_id = session.source_id;
        let expected_revision = detail
            .live_revision
            .unwrap_or_else(|| session.base_revision.clone());
        let memory_id = detail.entry.memory_id;

        self.memory_gov.action_busy = true;
        self.banner_error = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .activate_rule(ActivateRuleRequest {
                    memory_id,
                    expected_revision,
                    scope_pattern: scope_pattern.clone(),
                    priority: 0,
                    project_id: None,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                view.memory_gov.rule_scope_editor_open = false;
                match res {
                    Ok(rb) => {
                        view.info_notice = Some(format!(
                            "已升格为 L0 确定性硬规范（作用域：{}）",
                            rb.scope_pattern
                        ));
                        view.refresh_active_memory_detail(vault_id, source_id, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    pub(crate) fn deactivate_active_memory_rule(
        &mut self,
        rule_id: RuleId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let vault_id = session.vault_id;
        let source_id = session.source_id;
        self.memory_gov.action_busy = true;
        self.banner_error = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .deactivate_rule(DeactivateRuleRequest { rule_id })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(_) => {
                        view.info_notice = Some("已停用硬规范，条目降为普通已确认记忆".to_string());
                        view.refresh_active_memory_detail(vault_id, source_id, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    pub(crate) fn promote_active_memory_to_global(
        &mut self,
        target_global_vault_id: Option<VaultId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.clone() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if session.dirty {
            self.info_notice = Some("请等待实时保存完成后再提升至全局记忆库".to_string());
            cx.notify();
            return;
        }
        let expected_revision = detail
            .live_revision
            .unwrap_or_else(|| session.base_revision.clone());
        let memory_id = detail.entry.memory_id;
        self.memory_gov.action_busy = true;
        self.banner_error = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let resolved_global_id = match target_global_vault_id {
                Some(id) => Ok((id, false)),
                None => client
                    .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
                        scope: MemoryScope::Global,
                        name: None,
                    })
                    .await
                    .map(|v| (v.vault_id, true)),
            };
            let res = match resolved_global_id {
                Ok((gvid, auto_created)) => client
                    .promote_memory_to_global(PromoteMemoryToGlobalRequest {
                        memory_id,
                        expected_revision,
                        target_global_vault_id: gvid,
                    })
                    .await
                    .map(|promoted| (promoted, auto_created)),
                Err(err) => Err(err),
            };
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok((promoted, auto_created)) => {
                        if auto_created {
                            view.refresh_known_vaults(window, cx);
                        }
                        view.info_notice = Some(format!(
                            "已提升至全局记忆库：{}",
                            promoted.global_entry.relative_path
                        ));
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    pub(crate) fn rollback_active_memory(
        &mut self,
        snapshot_id: SnapshotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.memory_gov.active_detail.clone() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if session.dirty {
            self.info_notice = Some("当前有未保存修改，请等待保存完成后再执行回滚".to_string());
            cx.notify();
            return;
        }
        let expected_revision = detail
            .live_revision
            .unwrap_or_else(|| session.base_revision.clone());
        let memory_id = detail.entry.memory_id;
        let rel_path = session.relative_path.clone();

        self.memory_gov.action_busy = true;
        self.banner_error = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .rollback_memory(RollbackMemoryRequest {
                    memory_id,
                    snapshot_id,
                    expected_revision,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.memory_gov.action_busy = false;
                match res {
                    Ok(_) => {
                        view.info_notice =
                            Some("已回滚到上一版本快照，并保留回滚前备份".to_string());
                        view.open_document_now(rel_path, None, false, window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._memory_task = Some(task);
    }

    /// Renders the inline Memory Governance Bar above the editor/preview when a Memory vault
    /// document is open (spec S3).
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

        let global_target = self
            .known_vaults
            .iter()
            .find(|v| {
                v.available
                    && v.kind == VaultKind::Memory
                    && v.memory_scope == Some(MemoryScope::Global)
                    && v.vault_id != vault.vault_id
            })
            .map(|v| v.vault_id);

        let scope_label = vault
            .memory_scope
            .map(MemoryScope::label_zh)
            .unwrap_or("记忆库");

        let (state_label, state_fg, state_bg) = match detail.map(|d| d.entry.trust_state) {
            Some(MemoryTrustState::ActiveRule) => (
                MemoryTrustState::ActiveRule.label_zh(),
                p.accent,
                p.accent_soft,
            ),
            Some(MemoryTrustState::Approved) => (
                MemoryTrustState::Approved.label_zh(),
                p.status_ok,
                p.status_ok.opacity(0.14),
            ),
            Some(MemoryTrustState::AiUnreviewed) => (
                MemoryTrustState::AiUnreviewed.label_zh(),
                p.status_warn,
                p.status_warn_bg,
            ),
            Some(MemoryTrustState::ChangedPendingReview) => (
                MemoryTrustState::ChangedPendingReview.label_zh(),
                p.status_err,
                p.status_err_bg,
            ),
            Some(other) => (other.label_zh(), p.text_secondary, p.hover_bg),
            None => (
                if self.memory_gov.loading {
                    "加载记忆状态…"
                } else {
                    "记忆条目"
                },
                p.text_secondary,
                p.hover_bg,
            ),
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

        let mut top_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full();

        let mut left = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(radius::SM)
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .text_size(ui_rem(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child(scope_label),
            )
            .child(
                div()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(radius::SM)
                    .bg(state_bg)
                    .text_size(ui_rem(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(state_fg)
                    .child(state_label),
            );

        if let Some(d) = detail {
            left = left.child(
                div()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!("类型：{}", d.entry.kind.label_zh())),
            );
            if let Some(ref rb) = d.rule_binding {
                left = left.child(
                    div()
                        .text_size(ui_rem(11.0))
                        .text_color(p.accent)
                        .child(format!("作用域：{}", rb.scope_pattern)),
                );
            }
            if d.revision_drifted {
                left = left.child(
                    div()
                        .text_size(ui_rem(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.status_err)
                        .child("外部变更待复核"),
                );
            }
        }

        let mut right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_none();

        if let Some(d) = detail {
            let trust = d.entry.trust_state;
            if matches!(
                trust,
                MemoryTrustState::AiUnreviewed
                    | MemoryTrustState::Proposed
                    | MemoryTrustState::ChangedPendingReview
            ) {
                right = right.child(
                    labeled_icon_button(
                        "mem-approve-btn",
                        WeftleafIcon::Check,
                        "批准确认",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .primary()
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.review_active_memory(ReviewMemoryAction::Approve, window, cx);
                    })),
                );
            }

            if let Some(ref rb) = d.rule_binding
                && trust == MemoryTrustState::ActiveRule
            {
                let rid = rb.rule_id;
                right = right.child(
                    labeled_icon_button(
                        "mem-deact-rule-btn",
                        WeftleafIcon::PinOff,
                        "停用规则",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.deactivate_active_memory_rule(rid, window, cx);
                    })),
                );
            } else if trust != MemoryTrustState::Archived && trust != MemoryTrustState::Rejected {
                right = right.child(
                    labeled_icon_button(
                        "mem-act-rule-toggle-btn",
                        WeftleafIcon::Pin,
                        "升格硬规范",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.memory_gov.rule_scope_editor_open =
                            !view.memory_gov.rule_scope_editor_open;
                        if view.memory_gov.rule_scope_editor_open {
                            view.memory_gov
                                .rule_scope_input
                                .update(cx, |input, cx| input.focus(window, cx));
                        }
                        cx.notify();
                    })),
                );
            }

            if d.entry.scope == MemoryScope::Project
                && trust != MemoryTrustState::Archived
                && trust != MemoryTrustState::Rejected
            {
                right = right.child(
                    labeled_icon_button(
                        "mem-promote-global-btn",
                        WeftleafIcon::ExternalLink,
                        "提升至全局",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.promote_active_memory_to_global(global_target, window, cx);
                    })),
                );
            }

            if let Some(latest_snap) = d.snapshots.first() {
                let snap_id = latest_snap.snapshot_id;
                let label = format!("回滚上版 ({})", d.snapshots.len());
                right = right.child(
                    labeled_icon_button(
                        "mem-rollback-btn",
                        WeftleafIcon::RotateCcw,
                        label,
                        14.0,
                        false,
                    )
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.rollback_active_memory(snap_id, window, cx);
                    })),
                );
            }

            if trust != MemoryTrustState::Archived {
                right = right.child(
                    labeled_icon_button(
                        "mem-archive-btn",
                        WeftleafIcon::Trash2,
                        "归档",
                        14.0,
                        false,
                    )
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.review_active_memory(ReviewMemoryAction::Archive, window, cx);
                    })),
                );
            }
        }

        right = right.child(
            labeled_icon_button(
                "mem-ai-bindings-btn",
                WeftleafIcon::SquareTerminal,
                "AI 接入",
                14.0,
                false,
            )
            .xsmall()
            .ghost()
            .on_click(cx.listener(|view, _, window, cx| {
                view.open_settings_ai_bindings(window, cx);
            })),
        );

        top_row = top_row.child(left).child(right);
        bar = bar.child(top_row);

        if self.memory_gov.rule_scope_editor_open {
            bar = bar.child(render_rule_scope_confirm_row(
                &self.memory_gov.rule_scope_input,
                busy,
                p,
                cx,
            ));
        }

        Some(bar.into_any_element())
    }
}

fn render_rule_scope_confirm_row(
    input: &Entity<InputState>,
    busy: bool,
    p: WeftleafPalette,
    cx: &mut Context<WeftleafApp>,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .pt(px(4.0))
        .border_t_1()
        .border_color(p.border_subtle)
        .child(
            div()
                .text_size(ui_rem(11.5))
                .text_color(p.text_secondary)
                .child("确认当前 revision 并绑定规则作用域："),
        )
        .child(div().w(px(220.0)).child(Input::new(input)))
        .child(
            Button::new("mem-confirm-rule-btn")
                .xsmall()
                .primary()
                .disabled(busy)
                .label("确认生效")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.activate_active_memory_rule(window, cx);
                })),
        )
        .child(
            Button::new("mem-cancel-rule-btn")
                .xsmall()
                .ghost()
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.memory_gov.rule_scope_editor_open = false;
                    cx.notify();
                })),
        )
        .into_any_element()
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
