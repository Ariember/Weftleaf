//! Multi-tab workspace state machine for `weftleaf-desktop`.
//!
//! Keeps tab ordering, active selection, pinning (锁定), duplicate/close rules,
//! per-tab view mode & navigation history, and rename propagation pure and
//! thoroughly unit-testable without requiring a GPUI window.

use weftleaf_core::{
    NoteMetadata, SourceId, SourceRevision, is_canvas_path, is_markdown_path, strip_canvas_ext,
};
use weftleaf_markdown::MermaidDisplayMode;

use crate::canvas_state::CanvasSession;
use crate::view_models::{EditorSession, FilePreviewSession, NavigationHistory, ViewMode};

/// Soft upper bound on simultaneously open tabs to keep memory and rendering predictable.
pub const MAX_OPEN_TABS: usize = 64;

/// Stable identity of an open workspace tab across reorders and closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

/// What a workspace tab currently displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabTarget {
    /// Blank new tab with quick-start actions.
    Empty,
    /// A vault-relative Markdown note.
    Note { relative_path: String },
    /// A vault-relative JSON Canvas (`.canvas`) infinite whiteboard.
    Canvas { relative_path: String },
    /// A vault-relative non-Markdown file opened in read-only preview.
    FilePreview { relative_path: String },
    /// The interactive vault relation graph.
    Graph,
}

impl TabTarget {
    pub fn from_relative_path(relative_path: String) -> Self {
        if is_markdown_path(&relative_path) {
            Self::Note { relative_path }
        } else if is_canvas_path(&relative_path) {
            Self::Canvas { relative_path }
        } else {
            Self::FilePreview { relative_path }
        }
    }

    pub fn relative_path(&self) -> Option<&str> {
        match self {
            Self::Note { relative_path }
            | Self::Canvas { relative_path }
            | Self::FilePreview { relative_path } => Some(relative_path.as_str()),
            Self::Empty | Self::Graph => None,
        }
    }

    pub fn is_note(&self) -> bool {
        matches!(self, Self::Note { .. })
    }

    pub fn is_graph(&self) -> bool {
        matches!(self, Self::Graph)
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn matches_path(&self, path: &str) -> bool {
        self.relative_path()
            .is_some_and(|p| p.eq_ignore_ascii_case(path))
    }

    /// Short human-readable title shown on the tab strip.
    pub fn display_title(&self) -> String {
        match self {
            Self::Empty => "新标签页".to_string(),
            Self::Graph => "关系图谱".to_string(),
            Self::Note { relative_path } => {
                let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
                strip_markdown_ext(file_name).to_string()
            }
            Self::Canvas { relative_path } => {
                let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
                strip_canvas_ext(file_name).to_string()
            }
            Self::FilePreview { relative_path } => relative_path
                .rsplit('/')
                .next()
                .unwrap_or(relative_path)
                .to_string(),
        }
    }
}

fn strip_markdown_ext(name: &str) -> &str {
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".markdown"))
        .or_else(|| name.strip_suffix(".MD"))
        .or_else(|| name.strip_suffix(".MARKDOWN"))
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name)
}

/// Complete state owned by one workspace tab.
#[derive(Clone)]
pub struct WorkspaceTab {
    pub id: TabId,
    pub target: TabTarget,
    pub pinned: bool,
    pub view_mode: ViewMode,
    pub mermaid_preview_mode: MermaidDisplayMode,
    pub history: NavigationHistory,
    /// Stashed editor session when this tab is inactive (or synced while active).
    pub session: Option<EditorSession>,
    /// Stashed infinite canvas session when this tab is inactive.
    pub canvas_session: Option<CanvasSession>,
    /// Stashed file preview session when this tab is inactive.
    pub file_preview: Option<FilePreviewSession>,
    /// Stashed outline/backlinks metadata for this tab.
    pub note_metadata: Option<NoteMetadata>,
}

impl WorkspaceTab {
    pub fn new(
        id: TabId,
        target: TabTarget,
        view_mode: ViewMode,
        mermaid_preview_mode: MermaidDisplayMode,
    ) -> Self {
        Self {
            id,
            target,
            pinned: false,
            view_mode,
            mermaid_preview_mode,
            history: NavigationHistory::default(),
            session: None,
            canvas_session: None,
            file_preview: None,
            note_metadata: None,
        }
    }

    pub fn title(&self) -> String {
        self.target.display_title()
    }

    pub fn is_dirty(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.dirty)
            || self.canvas_session.as_ref().is_some_and(|c| c.dirty)
    }
}

/// Routing decision for a normal (non-right-click) note selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultNavPlan {
    /// Open inside the current active tab (creating the first tab if none exist).
    ReuseActive,
    /// Active tab is pinned; switch to an already-open tab for the target path.
    SwitchExisting(TabId),
    /// Active tab is pinned and target is not open yet; open a new unpinned tab.
    OpenNewTab,
}

/// Manages the ordered strip of workspace tabs and the currently active tab.
#[derive(Default)]
pub struct TabManager {
    tabs: Vec<WorkspaceTab>,
    active_id: Option<TabId>,
    /// Last non-graph tab activated, so `ToggleGraph` can smoothly return to it.
    last_non_graph_id: Option<TabId>,
    next_id: u64,
}

impl TabManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tabs(&self) -> &[WorkspaceTab] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut [WorkspaceTab] {
        &mut self.tabs
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active_id
    }

    pub fn active_index(&self) -> Option<usize> {
        let id = self.active_id?;
        self.index_of(id)
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn get(&self, id: TabId) -> Option<&WorkspaceTab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: TabId) -> Option<&mut WorkspaceTab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn get_by_index(&self, index: usize) -> Option<&WorkspaceTab> {
        self.tabs.get(index)
    }

    pub fn active(&self) -> Option<&WorkspaceTab> {
        let id = self.active_id?;
        self.get(id)
    }

    pub fn active_mut(&mut self) -> Option<&mut WorkspaceTab> {
        let id = self.active_id?;
        self.get_mut(id)
    }

    pub fn last_non_graph_id(&self) -> Option<TabId> {
        self.last_non_graph_id.filter(|id| self.get(*id).is_some())
    }

    pub fn clear(&mut self) {
        self.tabs.clear();
        self.active_id = None;
        self.last_non_graph_id = None;
    }

    fn alloc_id(&mut self) -> TabId {
        self.next_id = self.next_id.saturating_add(1);
        TabId(self.next_id)
    }

    /// Number of pinned tabs sitting at the leading edge of the strip.
    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Finds the first tab showing `relative_path` (case-insensitive).
    pub fn find_by_path(&self, relative_path: &str) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| t.target.matches_path(relative_path))
            .map(|t| t.id)
    }

    /// Finds the first tab showing the relation graph.
    pub fn find_graph(&self) -> Option<TabId> {
        self.tabs.iter().find(|t| t.target.is_graph()).map(|t| t.id)
    }

    /// Finds an existing loaded `EditorSession` for `relative_path` from another open tab.
    pub fn cached_session_for_path(&self, relative_path: &str) -> Option<&EditorSession> {
        self.tabs
            .iter()
            .filter(|t| t.target.matches_path(relative_path))
            .find_map(|t| t.session.as_ref())
    }

    /// Ensures there is an active tab; if none exist, creates an empty tab and activates it.
    pub fn ensure_active_tab(
        &mut self,
        default_view_mode: ViewMode,
        default_mermaid: MermaidDisplayMode,
    ) -> TabId {
        if let Some(id) = self.active_id
            && self.get(id).is_some()
        {
            return id;
        }
        if let Some(first) = self.tabs.first() {
            let id = first.id;
            self.set_active(id);
            return id;
        }
        self.open_new_tab(TabTarget::Empty, default_view_mode, default_mermaid, true)
    }

    /// Sets the active tab and records `last_non_graph_id` when leaving a non-graph tab.
    pub fn set_active(&mut self, id: TabId) -> bool {
        if self.get(id).is_none() {
            return false;
        }
        if let Some(prev_id) = self.active_id
            && prev_id != id
            && self.get(prev_id).is_some_and(|t| !t.target.is_graph())
        {
            self.last_non_graph_id = Some(prev_id);
        }
        self.active_id = Some(id);
        true
    }

    /// Appends a new unpinned tab at the end of the strip (evicting the oldest inactive
    /// unpinned tab if `MAX_OPEN_TABS` is reached).
    pub fn open_new_tab(
        &mut self,
        target: TabTarget,
        view_mode: ViewMode,
        mermaid_preview_mode: MermaidDisplayMode,
        activate: bool,
    ) -> TabId {
        self.evict_if_full();
        let id = self.alloc_id();
        let tab = WorkspaceTab::new(id, target, view_mode, mermaid_preview_mode);
        self.tabs.push(tab);
        if activate || self.active_id.is_none() {
            self.set_active(id);
        }
        id
    }

    /// Duplicates `source_id` right after it (always unpinned, placed after the pinned zone).
    pub fn duplicate_tab(&mut self, source_id: TabId, activate: bool) -> Option<TabId> {
        let idx = self.index_of(source_id)?;
        let src = self.tabs[idx].clone();
        self.evict_if_full();
        // Recalculate after possible eviction.
        let insert_idx = self
            .index_of(source_id)
            .map(|i| (i + 1).max(self.pinned_count()))
            .unwrap_or(self.tabs.len());
        let id = self.alloc_id();
        let mut dup = WorkspaceTab::new(id, src.target, src.view_mode, src.mermaid_preview_mode);
        dup.session = src.session;
        dup.file_preview = src.file_preview;
        dup.note_metadata = src.note_metadata;
        self.tabs.insert(insert_idx.min(self.tabs.len()), dup);
        if activate {
            self.set_active(id);
        }
        Some(id)
    }

    /// Decides how a default click on `target_path` should route without mutating state:
    /// - Normally reuses the active unpinned tab (never creating a new tab).
    /// - If the active tab is pinned on a different path, switches to an existing tab for
    ///   `target_path` if one is already open, or opens a new unpinned tab.
    pub fn plan_default_navigation(&self, target_path: &str) -> DefaultNavPlan {
        let Some(active) = self.active() else {
            return DefaultNavPlan::ReuseActive;
        };
        if !active.pinned || active.target.matches_path(target_path) {
            return DefaultNavPlan::ReuseActive;
        }
        if let Some(existing) = self.find_by_path(target_path) {
            DefaultNavPlan::SwitchExisting(existing)
        } else {
            DefaultNavPlan::OpenNewTab
        }
    }

    /// Toggles `pinned` on `id` and keeps pinned tabs grouped at the start of the strip.
    pub fn toggle_pin(&mut self, id: TabId) -> Option<bool> {
        let idx = self.index_of(id)?;
        let mut tab = self.tabs.remove(idx);
        tab.pinned = !tab.pinned;
        let pinned = tab.pinned;
        let dest = self.pinned_count();
        self.tabs.insert(dest, tab);
        Some(pinned)
    }

    /// Closes a single unpinned tab. Returns `true` if removed.
    pub fn close_tab(&mut self, id: TabId) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        if self.tabs[idx].pinned {
            return false;
        }
        let was_active = self.active_id == Some(id);
        self.tabs.remove(idx);
        if self.last_non_graph_id == Some(id) {
            self.last_non_graph_id = None;
        }
        if was_active {
            self.active_id = if self.tabs.is_empty() {
                None
            } else {
                let next_idx = idx.min(self.tabs.len() - 1);
                Some(self.tabs[next_idx].id)
            };
        }
        true
    }

    /// Closes every unpinned tab other than `keep_id`. Returns count closed.
    pub fn close_other_tabs(&mut self, keep_id: TabId) -> usize {
        if self.get(keep_id).is_none() {
            return 0;
        }
        let before = self.tabs.len();
        self.tabs.retain(|t| t.id == keep_id || t.pinned);
        let closed = before.saturating_sub(self.tabs.len());
        if self.active_id.is_none_or(|id| self.get(id).is_none()) {
            self.active_id = Some(keep_id);
        }
        if self
            .last_non_graph_id
            .is_some_and(|id| self.get(id).is_none())
        {
            self.last_non_graph_id = None;
        }
        closed
    }

    /// Closes every unpinned tab strictly to the right of `anchor_id`. Returns count closed.
    pub fn close_tabs_to_right(&mut self, anchor_id: TabId) -> usize {
        let Some(anchor_idx) = self.index_of(anchor_id) else {
            return 0;
        };
        let before = self.tabs.len();
        let mut idx = 0usize;
        self.tabs.retain(|t| {
            let keep = idx <= anchor_idx || t.pinned;
            idx += 1;
            keep
        });
        let closed = before.saturating_sub(self.tabs.len());
        if self.active_id.is_none_or(|id| self.get(id).is_none()) {
            self.active_id = Some(anchor_id);
        }
        if self
            .last_non_graph_id
            .is_some_and(|id| self.get(id).is_none())
        {
            self.last_non_graph_id = None;
        }
        closed
    }

    /// Closes all unpinned tabs. Returns count closed.
    pub fn close_all_unpinned(&mut self) -> usize {
        let before = self.tabs.len();
        self.tabs.retain(|t| t.pinned);
        let closed = before.saturating_sub(self.tabs.len());
        if self.active_id.is_none_or(|id| self.get(id).is_none()) {
            self.active_id = self.tabs.last().map(|t| t.id);
        }
        if self
            .last_non_graph_id
            .is_some_and(|id| self.get(id).is_none())
        {
            self.last_non_graph_id = None;
        }
        closed
    }

    pub fn has_closable_other_tabs(&self, keep_id: TabId) -> bool {
        self.tabs.iter().any(|t| t.id != keep_id && !t.pinned)
    }

    pub fn has_closable_tabs_to_right(&self, anchor_id: TabId) -> bool {
        let Some(anchor_idx) = self.index_of(anchor_id) else {
            return false;
        };
        self.tabs.iter().skip(anchor_idx + 1).any(|t| !t.pinned)
    }

    pub fn has_any_closable_tabs(&self) -> bool {
        self.tabs.iter().any(|t| !t.pinned)
    }

    /// Whether the active tab would be removed by closing other tabs than `keep_id`.
    pub fn close_others_affects_active(&self, keep_id: TabId) -> bool {
        self.active().is_some_and(|a| a.id != keep_id && !a.pinned)
    }

    /// Whether the active tab would be removed by closing tabs to the right of `anchor_id`.
    pub fn close_right_affects_active(&self, anchor_id: TabId) -> bool {
        let (Some(anchor_idx), Some(active_idx)) = (self.index_of(anchor_id), self.active_index())
        else {
            return false;
        };
        active_idx > anchor_idx && !self.tabs[active_idx].pinned
    }

    /// Whether the active tab would be removed by closing all unpinned tabs.
    pub fn close_all_affects_active(&self) -> bool {
        self.active().is_some_and(|a| !a.pinned)
    }

    /// Cycles to the next (`+1`) or previous (`-1`) tab. Returns the newly selected `TabId` if changed.
    pub fn step_active_id(&self, delta: isize) -> Option<TabId> {
        if self.tabs.len() < 2 {
            return None;
        }
        let cur = self.active_index()?;
        let len = self.tabs.len() as isize;
        let next = (cur as isize + delta).rem_euclid(len) as usize;
        let next_id = self.tabs[next].id;
        (Some(next_id) != self.active_id).then_some(next_id)
    }

    /// Propagates a file rename across every open tab (notes, canvases, file previews) and history.
    pub fn rename_note(&mut self, old_path: &str, new_path: &str) {
        for tab in &mut self.tabs {
            if let TabTarget::Note { relative_path }
            | TabTarget::Canvas { relative_path }
            | TabTarget::FilePreview { relative_path } = &mut tab.target
                && relative_path.eq_ignore_ascii_case(old_path)
            {
                *relative_path = new_path.to_string();
            }
            if let Some(session) = tab.session.as_mut()
                && session.relative_path.eq_ignore_ascii_case(old_path)
            {
                session.relative_path = new_path.to_string();
            }
            if let Some(canvas) = tab.canvas_session.as_mut()
                && canvas.relative_path.eq_ignore_ascii_case(old_path)
            {
                canvas.relative_path = new_path.to_string();
            }
            if let Some(fp) = tab.file_preview.as_mut()
                && fp.preview.relative_path.eq_ignore_ascii_case(old_path)
            {
                fp.preview.relative_path = new_path.to_string();
            }
            tab.history.rename_note(old_path, new_path);
        }
    }

    /// Force-closes every tab (including pinned tabs) pointing to a deleted file path and purges
    /// that path from remaining tabs' navigation histories. Returns `true` if the active tab was
    /// closed.
    pub fn close_tabs_for_path(&mut self, deleted_path: &str) -> bool {
        let prev_active_idx = self.active_index();
        let active_was_deleted = self.active().is_some_and(|tab| {
            tab.target
                .relative_path()
                .is_some_and(|p| p.eq_ignore_ascii_case(deleted_path))
        });

        self.tabs.retain(|tab| {
            !tab.target
                .relative_path()
                .is_some_and(|p| p.eq_ignore_ascii_case(deleted_path))
        });

        for tab in &mut self.tabs {
            tab.history.remove_note(deleted_path);
        }

        if self
            .last_non_graph_id
            .is_some_and(|id| self.get(id).is_none())
        {
            self.last_non_graph_id = None;
        }

        if active_was_deleted {
            self.active_id = if self.tabs.is_empty() {
                None
            } else {
                let next_idx = prev_active_idx
                    .unwrap_or(0)
                    .min(self.tabs.len().saturating_sub(1));
                Some(self.tabs[next_idx].id)
            };
        }
        active_was_deleted
    }

    /// Propagates a committed save revision to any inactive tabs showing the same `SourceId`.
    pub fn sync_saved_source(
        &mut self,
        source_id: SourceId,
        new_revision: &SourceRevision,
        renamed_to: Option<&str>,
    ) {
        for tab in &mut self.tabs {
            if let Some(session) = tab.session.as_mut()
                && session.source_id == source_id
            {
                session.base_revision = new_revision.clone();
                session.dirty = false;
                session.external_notice = None;
                session.pending_recovery = None;
                if let Some(new_rel) = renamed_to {
                    session.relative_path = new_rel.to_string();
                }
            }
            if let Some(canvas) = tab.canvas_session.as_mut()
                && canvas.source_id == source_id
            {
                canvas.base_revision = new_revision.clone();
                canvas.dirty = false;
                canvas.external_notice = None;
                if let Some(new_rel) = renamed_to {
                    canvas.relative_path = new_rel.to_string();
                }
            }
            if let Some(new_rel) = renamed_to
                && let Some(session) = &tab.session
                && session.source_id == source_id
                && let TabTarget::Note { relative_path } = &mut tab.target
            {
                *relative_path = new_rel.to_string();
            }
        }
    }

    fn evict_if_full(&mut self) {
        if self.tabs.len() < MAX_OPEN_TABS {
            return;
        }
        // Prefer evicting the oldest inactive unpinned tab.
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| !t.pinned && Some(t.id) != self.active_id)
        {
            let removed = self.tabs.remove(idx);
            if self.last_non_graph_id == Some(removed.id) {
                self.last_non_graph_id = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(path: &str) -> TabTarget {
        TabTarget::Note {
            relative_path: path.to_string(),
        }
    }

    #[test]
    fn default_navigation_reuses_active_unpinned_tab() {
        let mut mgr = TabManager::new();
        assert_eq!(
            mgr.plan_default_navigation("a.md"),
            DefaultNavPlan::ReuseActive
        );
        mgr.open_new_tab(
            note("a.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            true,
        );
        assert_eq!(mgr.len(), 1);
        assert_eq!(
            mgr.plan_default_navigation("b.md"),
            DefaultNavPlan::ReuseActive
        );
        assert_eq!(mgr.len(), 1);
    }

    #[test]
    fn pinned_active_tab_is_protected_on_default_navigation() {
        let mut mgr = TabManager::new();
        let t1 = mgr.open_new_tab(
            note("pinned.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            true,
        );
        assert_eq!(mgr.toggle_pin(t1), Some(true));

        // Clicking the pinned tab's own note stays in place.
        assert_eq!(
            mgr.plan_default_navigation("pinned.md"),
            DefaultNavPlan::ReuseActive
        );
        // Clicking another note must NOT overwrite the pinned tab.
        assert_eq!(
            mgr.plan_default_navigation("other.md"),
            DefaultNavPlan::OpenNewTab
        );

        let t2 = mgr.open_new_tab(
            note("other.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            false,
        );
        // Clicking an already-open tab's note while on pinned tab switches to it instead of duplicating.
        assert_eq!(
            mgr.plan_default_navigation("other.md"),
            DefaultNavPlan::SwitchExisting(t2)
        );
    }

    #[test]
    fn pin_and_unpin_maintain_leading_pinned_zone() {
        let mut mgr = TabManager::new();
        let a = mgr.open_new_tab(
            note("a.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        let b = mgr.open_new_tab(
            note("b.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        let c = mgr.open_new_tab(
            note("c.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );

        assert_eq!(mgr.toggle_pin(c), Some(true));
        let ids: Vec<TabId> = mgr.tabs().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![c, a, b]);
        assert_eq!(mgr.pinned_count(), 1);

        assert_eq!(mgr.toggle_pin(b), Some(true));
        let ids: Vec<TabId> = mgr.tabs().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![c, b, a]);
        assert_eq!(mgr.pinned_count(), 2);

        // Unpinning `c` places it right after remaining pinned tabs.
        assert_eq!(mgr.toggle_pin(c), Some(false));
        let ids: Vec<TabId> = mgr.tabs().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![b, c, a]);
        assert_eq!(mgr.pinned_count(), 1);
    }

    #[test]
    fn close_operations_respect_pinned_tabs_and_update_active() {
        let mut mgr = TabManager::new();
        let a = mgr.open_new_tab(
            note("a.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        let b = mgr.open_new_tab(
            note("b.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        let c = mgr.open_new_tab(
            note("c.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        let d = mgr.open_new_tab(
            note("d.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );

        mgr.toggle_pin(a);
        assert!(!mgr.close_tab(a), "pinned tab cannot be closed directly");

        // Close tabs to the right of b -> closes c and d.
        assert!(mgr.has_closable_tabs_to_right(b));
        assert!(mgr.close_right_affects_active(b));
        assert_eq!(mgr.close_tabs_to_right(b), 2);
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![a, b]
        );
        assert_eq!(mgr.active_id(), Some(b));

        // Add e, then close other tabs keeping e -> keeps pinned `a` and `e`.
        let e = mgr.open_new_tab(
            note("e.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        assert_eq!(mgr.close_other_tabs(e), 1);
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![a, e]
        );

        // Close all unpinned -> only pinned `a` survives.
        assert_eq!(mgr.close_all_unpinned(), 1);
        assert_eq!(mgr.tabs().iter().map(|t| t.id).collect::<Vec<_>>(), vec![a]);
        assert_eq!(mgr.active_id(), Some(a));
        assert!(!mgr.has_any_closable_tabs());
        let _ = (c, d);
    }

    #[test]
    fn duplicate_tab_inserts_adjacent_unpinned_copy() {
        let mut mgr = TabManager::new();
        let a = mgr.open_new_tab(
            note("a.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Source,
            true,
        );
        let b = mgr.open_new_tab(
            note("b.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            false,
        );
        mgr.toggle_pin(a);

        let dup = mgr.duplicate_tab(a, true).unwrap();
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![a, dup, b]
        );
        let dup_tab = mgr.get(dup).unwrap();
        assert!(!dup_tab.pinned);
        assert_eq!(dup_tab.view_mode, ViewMode::Preview);
        assert_eq!(dup_tab.mermaid_preview_mode, MermaidDisplayMode::Source);
        assert_eq!(mgr.active_id(), Some(dup));
    }

    #[test]
    fn cycle_tabs_wraps_forward_and_backward() {
        let mut mgr = TabManager::new();
        let a = mgr.open_new_tab(
            note("a.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            true,
        );
        assert_eq!(mgr.step_active_id(1), None);

        let b = mgr.open_new_tab(
            note("b.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            false,
        );
        let c = mgr.open_new_tab(
            note("c.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            false,
        );
        assert_eq!(mgr.step_active_id(1), Some(b));
        assert_eq!(mgr.step_active_id(-1), Some(c));
        mgr.set_active(c);
        assert_eq!(mgr.step_active_id(1), Some(a));
    }

    #[test]
    fn rename_note_propagates_to_tabs_and_history() {
        let mut mgr = TabManager::new();
        let t1 = mgr.open_new_tab(
            note("信息论/旧标题.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            true,
        );
        let t2 = mgr.open_new_tab(
            note("other.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            false,
        );
        mgr.get_mut(t2)
            .unwrap()
            .history
            .push_visit(crate::view_models::NavTarget::Note(
                "信息论/旧标题.md".to_string(),
            ));

        mgr.rename_note("信息论/旧标题.md", "信息论/新标题.md");
        assert_eq!(mgr.get(t1).unwrap().title(), "新标题");
        assert!(mgr.get(t1).unwrap().target.matches_path("信息论/新标题.md"));
        assert_eq!(
            mgr.get_mut(t2).unwrap().history.go_back(None),
            Some(crate::view_models::NavTarget::Note(
                "信息论/新标题.md".to_string()
            ))
        );
    }

    #[test]
    fn open_tabs_respects_max_cap() {
        let mut mgr = TabManager::new();
        for i in 0..(MAX_OPEN_TABS + 8) {
            mgr.open_new_tab(
                note(&format!("note-{i}.md")),
                ViewMode::Preview,
                MermaidDisplayMode::Diagram,
                true,
            );
        }
        assert_eq!(mgr.len(), MAX_OPEN_TABS);
        assert!(mgr.active().is_some());
    }

    #[test]
    fn canvas_target_strips_extension_and_propagates_rename() {
        let mut mgr = TabManager::new();
        let target = TabTarget::from_relative_path("未命名.canvas".into());
        assert_eq!(target.display_title(), "未命名");
        assert_eq!(target.relative_path(), Some("未命名.canvas"));
        let tid = mgr.open_new_tab(target, ViewMode::Source, MermaidDisplayMode::Diagram, true);
        mgr.rename_note("未命名.canvas", "架构白板.canvas");
        assert_eq!(mgr.get(tid).unwrap().title(), "架构白板");
        assert!(mgr.get(tid).unwrap().target.matches_path("架构白板.canvas"));
    }

    #[test]
    fn close_tabs_for_path_removes_pinned_and_prunes_history() {
        let mut mgr = TabManager::new();
        let t1 = mgr.open_new_tab(
            note("实验报告 副本.md"),
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            true,
        );
        mgr.toggle_pin(t1);
        let t2 = mgr.open_new_tab(
            note("保留笔记.md"),
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            false,
        );
        mgr.get_mut(t2)
            .unwrap()
            .history
            .push_visit(crate::view_models::NavTarget::Note(
                "实验报告 副本.md".to_string(),
            ));

        assert!(mgr.close_tabs_for_path("实验报告 副本.md"));
        assert_eq!(mgr.len(), 1);
        assert_eq!(mgr.active_id(), Some(t2));
        assert_eq!(mgr.get_mut(t2).unwrap().history.go_back(None), None);
    }
}
