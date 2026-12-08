//! Split-pane binary layout tree, per-pane state snapshots, and multi-window registry
//! for `weftleaf-desktop`.
//!
//! Keeps split geometry topology (left-right / top-bottom / nested splits, collapse on last tab
//! close, top-edge and top-right-corner queries for titlebar integration) pure and thoroughly
//! unit-testable without requiring a GPUI window.

use gpui_kit::{App, BorrowAppContext as _, Global, ScrollHandle, WeakEntity};
use weftleaf_core::NoteMetadata;
use weftleaf_markdown::{
    MarkdownScrollController, MarkdownSelectionController, MermaidDisplayMode,
};

use crate::canvas_state::CanvasSession;
use crate::preview::PreviewCache;
use crate::tabs::TabManager;
use crate::view_models::{EditorSession, FilePreviewSession, NavigationHistory, ViewMode};
use crate::views::WeftleafApp;

/// Hard upper bound on simultaneously visible split panes per window so layout and
/// rendering budgets stay bounded and readable.
pub const MAX_SPLIT_PANES: usize = 8;

/// Stable identity of a split pane (tab group) within a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneId(pub u64);

/// Stable identity of an internal split container node (used as a GPUI ElementId and
/// `ResizableState` key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SplitId(pub u64);

/// Direction in which a pane is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// Side-by-side split (左右分屏).
    Horizontal,
    /// Stacked top-and-bottom split (上下分屏).
    Vertical,
}

/// Recursive binary tree describing how the workspace center area is partitioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitNode {
    Leaf(PaneId),
    Split {
        id: SplitId,
        axis: SplitAxis,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    fn pane_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.pane_count() + second.pane_count(),
        }
    }

    fn collect_leaves(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    fn collect_split_ids(&self, out: &mut Vec<SplitId>) {
        if let Self::Split {
            id, first, second, ..
        } = self
        {
            out.push(*id);
            first.collect_split_ids(out);
            second.collect_split_ids(out);
        }
    }

    fn contains(&self, target: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == target,
            Self::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    fn split_leaf(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        split_id: SplitId,
        new_pane: PaneId,
    ) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split {
                    id: split_id,
                    axis,
                    first: Box::new(Self::Leaf(target)),
                    second: Box::new(Self::Leaf(new_pane)),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split_leaf(target, axis, split_id, new_pane)
                    || second.split_leaf(target, axis, split_id, new_pane)
            }
        }
    }

    /// Removes `target` from the tree, collapsing its immediate parent split into the surviving
    /// sibling. Returns `(removed, Option<collapsed_split_id>)`.
    fn remove_leaf(&mut self, target: PaneId) -> (bool, Option<SplitId>) {
        match self {
            Self::Leaf(_) => (false, None),
            Self::Split {
                id, first, second, ..
            } => {
                if matches!(first.as_ref(), Self::Leaf(leaf) if *leaf == target) {
                    let removed_split = *id;
                    let replacement = std::mem::replace(second.as_mut(), Self::Leaf(PaneId(0)));
                    *self = replacement;
                    return (true, Some(removed_split));
                }
                if matches!(second.as_ref(), Self::Leaf(leaf) if *leaf == target) {
                    let removed_split = *id;
                    let replacement = std::mem::replace(first.as_mut(), Self::Leaf(PaneId(0)));
                    *self = replacement;
                    return (true, Some(removed_split));
                }
                let (removed_left, split_left) = first.remove_leaf(target);
                if removed_left {
                    return (true, split_left);
                }
                second.remove_leaf(target)
            }
        }
    }

    /// Returns the pane sitting in the top-right corner of the workspace tree.
    fn top_right_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split {
                axis: SplitAxis::Horizontal,
                second,
                ..
            } => second.top_right_leaf(),
            Self::Split {
                axis: SplitAxis::Vertical,
                first,
                ..
            } => first.top_right_leaf(),
        }
    }

    /// Returns `true` if `target` touches the very top edge of the workspace container
    /// (so its tab bar shares the window titlebar drag zone).
    fn is_touching_top(&self, target: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == target,
            Self::Split {
                axis: SplitAxis::Horizontal,
                first,
                second,
                ..
            } => first.is_touching_top(target) || second.is_touching_top(target),
            Self::Split {
                axis: SplitAxis::Vertical,
                first,
                ..
            } => first.is_touching_top(target),
        }
    }
}

/// Pure split-pane layout manager owned by each `WeftleafApp` window.
#[derive(Debug, Clone)]
pub struct SplitLayout {
    root: SplitNode,
    active_pane: PaneId,
    next_pane_id: u64,
    next_split_id: u64,
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl SplitLayout {
    pub fn new() -> Self {
        let initial = PaneId(1);
        Self {
            root: SplitNode::Leaf(initial),
            active_pane: initial,
            next_pane_id: 2,
            next_split_id: 1,
        }
    }

    pub fn root(&self) -> &SplitNode {
        &self.root
    }

    pub fn active_pane(&self) -> PaneId {
        self.active_pane
    }

    pub fn set_active_pane(&mut self, pane_id: PaneId) -> bool {
        if self.root.contains(pane_id) {
            self.active_pane = pane_id;
            true
        } else {
            false
        }
    }

    pub fn pane_count(&self) -> usize {
        self.root.pane_count()
    }

    pub fn is_split(&self) -> bool {
        self.pane_count() > 1
    }

    pub fn can_split(&self) -> bool {
        self.pane_count() < MAX_SPLIT_PANES
    }

    pub fn leaf_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::with_capacity(self.pane_count());
        self.root.collect_leaves(&mut out);
        out
    }

    #[allow(dead_code)]
    pub fn split_ids(&self) -> Vec<SplitId> {
        let mut out = Vec::new();
        self.root.collect_split_ids(&mut out);
        out
    }

    pub fn top_right_leaf(&self) -> PaneId {
        self.root.top_right_leaf()
    }

    pub fn is_touching_top(&self, pane_id: PaneId) -> bool {
        self.root.is_touching_top(pane_id)
    }

    /// Splits `target` along `axis`, creating a new sibling pane and returning
    /// `(new_split_id, new_pane_id)`. Returns `None` if `target` does not exist or
    /// `MAX_SPLIT_PANES` has been reached.
    pub fn split_pane(&mut self, target: PaneId, axis: SplitAxis) -> Option<(SplitId, PaneId)> {
        if !self.can_split() || !self.root.contains(target) {
            return None;
        }
        let split_id = SplitId(self.next_split_id);
        self.next_split_id = self.next_split_id.saturating_add(1);
        let new_pane = PaneId(self.next_pane_id);
        self.next_pane_id = self.next_pane_id.saturating_add(1);

        if self.root.split_leaf(target, axis, split_id, new_pane) {
            Some((split_id, new_pane))
        } else {
            None
        }
    }

    /// Removes `target` if at least two panes exist. Returns `(fallback_active_pane, removed_split_id)`.
    /// Updates `active_pane` to an adjacent surviving leaf when `target` was active.
    pub fn remove_pane(&mut self, target: PaneId) -> Option<(PaneId, Option<SplitId>)> {
        if self.pane_count() <= 1 || !self.root.contains(target) {
            return None;
        }
        let leaves_before = self.leaf_ids();
        let target_ix = leaves_before.iter().position(|&id| id == target)?;
        let (removed, removed_split) = self.root.remove_leaf(target);
        if !removed {
            return None;
        }
        let leaves_after = self.leaf_ids();
        let next_active = if self.active_pane == target {
            leaves_after
                .get(target_ix.saturating_sub(1))
                .or_else(|| leaves_after.first())
                .copied()?
        } else {
            self.active_pane
        };
        self.active_pane = next_active;
        Some((next_active, removed_split))
    }

    /// Steps to the next or previous pane in reading order, wrapping around.
    pub fn adjacent_pane(&self, current: PaneId, delta: isize) -> Option<PaneId> {
        let leaves = self.leaf_ids();
        if leaves.len() <= 1 {
            return None;
        }
        let ix = leaves.iter().position(|&id| id == current)?;
        let len = leaves.len() as isize;
        let next_ix = ((ix as isize + delta).rem_euclid(len)) as usize;
        leaves.get(next_ix).copied()
    }

    /// Resets the layout to a single clean leaf pane (e.g. on vault switch).
    pub fn reset_single(&mut self) -> PaneId {
        let fresh = PaneId(self.next_pane_id);
        self.next_pane_id = self.next_pane_id.saturating_add(1);
        self.root = SplitNode::Leaf(fresh);
        self.active_pane = fresh;
        fresh
    }
}

/// Complete per-pane workspace state stashed while a pane is not the active focused pane.
pub struct PaneState {
    pub tabs: TabManager,
    pub tab_bar_scroll: ScrollHandle,
    pub view_mode: ViewMode,
    pub mermaid_preview_mode: MermaidDisplayMode,
    pub mermaid_mode_generation: u64,
    pub history: NavigationHistory,
    pub graph_open: bool,
    pub session: Option<EditorSession>,
    pub canvas_session: Option<CanvasSession>,
    pub file_preview: Option<FilePreviewSession>,
    pub preview_loading: bool,
    pub preview_scroll: MarkdownScrollController,
    pub preview_selection: MarkdownSelectionController,
    pub preview_cache: PreviewCache,
    pub source_mirror_scroll: ScrollHandle,
    pub note_metadata: Option<NoteMetadata>,
}

impl PaneState {
    pub fn new_empty(view_mode: ViewMode, mermaid_preview_mode: MermaidDisplayMode) -> Self {
        Self {
            tabs: TabManager::new(),
            tab_bar_scroll: ScrollHandle::new(),
            view_mode,
            mermaid_preview_mode,
            mermaid_mode_generation: 0,
            history: NavigationHistory::default(),
            graph_open: false,
            session: None,
            canvas_session: None,
            file_preview: None,
            preview_loading: false,
            preview_scroll: MarkdownScrollController::new(),
            preview_selection: MarkdownSelectionController::new(),
            preview_cache: PreviewCache::default(),
            source_mirror_scroll: ScrollHandle::new(),
            note_metadata: None,
        }
    }

    pub fn has_dirty_session(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.dirty)
            || self.canvas_session.as_ref().is_some_and(|c| c.dirty)
            || self.tabs.tabs().iter().any(|t| t.is_dirty())
    }
}

/// Application-wide registry of live `WeftleafApp` windows (main + popout windows)
/// for cross-window synchronization when files are saved, renamed, or deleted.
#[derive(Default)]
pub struct WindowRegistry {
    windows: Vec<WeakEntity<WeftleafApp>>,
}

impl Global for WindowRegistry {}

impl WindowRegistry {
    pub fn register(entity: WeakEntity<WeftleafApp>, cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        cx.update_global::<Self, _>(|reg, _| {
            reg.windows.retain(|w| w.upgrade().is_some());
            if !reg
                .windows
                .iter()
                .any(|w| w.entity_id() == entity.entity_id())
            {
                reg.windows.push(entity);
            }
        });
    }

    /// Returns live `WeakEntity` handles for all *other* open Weftleaf windows.
    pub fn other_windows(
        exclude: gpui_kit::EntityId,
        cx: &mut App,
    ) -> Vec<WeakEntity<WeftleafApp>> {
        if !cx.has_global::<Self>() {
            return Vec::new();
        }
        cx.update_global::<Self, _>(|reg, _| {
            reg.windows.retain(|w| w.upgrade().is_some());
            reg.windows
                .iter()
                .filter(|w| w.entity_id() != exclude)
                .cloned()
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pane_layout_invariants() {
        let layout = SplitLayout::new();
        let root_pane = layout.active_pane();
        assert_eq!(layout.pane_count(), 1);
        assert!(!layout.is_split());
        assert!(layout.can_split());
        assert_eq!(layout.leaf_ids(), vec![root_pane]);
        assert_eq!(layout.top_right_leaf(), root_pane);
        assert!(layout.is_touching_top(root_pane));
        assert_eq!(layout.adjacent_pane(root_pane, 1), None);
    }

    #[test]
    fn horizontal_and_vertical_nested_splits_track_top_edges_and_corners() {
        let mut layout = SplitLayout::new();
        let p1 = layout.active_pane();

        // Split left-right: [p1 | p2]
        let (s1, p2) = layout
            .split_pane(p1, SplitAxis::Horizontal)
            .expect("horizontal split");
        assert!(layout.is_split());
        assert_eq!(layout.pane_count(), 2);
        assert_eq!(layout.leaf_ids(), vec![p1, p2]);
        assert!(layout.is_touching_top(p1));
        assert!(layout.is_touching_top(p2));
        assert_eq!(layout.top_right_leaf(), p2);
        assert_eq!(layout.split_ids(), vec![s1]);

        // Split p2 top-bottom: [p1 | (p2 / p3)]
        let (_s2, p3) = layout
            .split_pane(p2, SplitAxis::Vertical)
            .expect("vertical split");
        assert_eq!(layout.pane_count(), 3);
        assert_eq!(layout.leaf_ids(), vec![p1, p2, p3]);
        assert!(layout.is_touching_top(p1));
        assert!(layout.is_touching_top(p2));
        assert!(!layout.is_touching_top(p3));
        assert_eq!(layout.top_right_leaf(), p2);
    }

    #[test]
    fn remove_pane_collapses_parent_and_selects_neighbor() {
        let mut layout = SplitLayout::new();
        let p1 = layout.active_pane();
        let (s1, p2) = layout.split_pane(p1, SplitAxis::Horizontal).unwrap();
        let (s2, p3) = layout.split_pane(p2, SplitAxis::Vertical).unwrap();
        assert!(layout.set_active_pane(p3));

        // Removing p3 collapses s2 and focuses p2.
        let (fallback, removed_split) = layout.remove_pane(p3).expect("remove p3");
        assert_eq!(fallback, p2);
        assert_eq!(removed_split, Some(s2));
        assert_eq!(layout.active_pane(), p2);
        assert_eq!(layout.leaf_ids(), vec![p1, p2]);

        // Removing p2 collapses s1 and returns to single-pane p1.
        let (fallback, removed_split) = layout.remove_pane(p2).expect("remove p2");
        assert_eq!(fallback, p1);
        assert_eq!(removed_split, Some(s1));
        assert!(!layout.is_split());
        assert_eq!(layout.active_pane(), p1);

        // Cannot remove the last remaining pane.
        assert!(layout.remove_pane(p1).is_none());
    }

    #[test]
    fn split_respects_max_pane_cap() {
        let mut layout = SplitLayout::new();
        let mut current = layout.active_pane();
        for _ in 1..MAX_SPLIT_PANES {
            let (_, next) = layout
                .split_pane(current, SplitAxis::Horizontal)
                .expect("split within cap");
            current = next;
        }
        assert_eq!(layout.pane_count(), MAX_SPLIT_PANES);
        assert!(!layout.can_split());
        assert!(layout.split_pane(current, SplitAxis::Vertical).is_none());
    }

    #[test]
    fn adjacent_pane_cycles_forward_and_backward() {
        let mut layout = SplitLayout::new();
        let p1 = layout.active_pane();
        let (_, p2) = layout.split_pane(p1, SplitAxis::Horizontal).unwrap();
        let (_, p3) = layout.split_pane(p2, SplitAxis::Vertical).unwrap();
        assert_eq!(layout.adjacent_pane(p1, 1), Some(p2));
        assert_eq!(layout.adjacent_pane(p3, 1), Some(p1));
        assert_eq!(layout.adjacent_pane(p1, -1), Some(p3));
    }

    #[test]
    fn reset_single_produces_fresh_unsplit_pane() {
        let mut layout = SplitLayout::new();
        let p1 = layout.active_pane();
        let _ = layout.split_pane(p1, SplitAxis::Horizontal).unwrap();
        let fresh = layout.reset_single();
        assert_ne!(fresh, p1);
        assert!(!layout.is_split());
        assert_eq!(layout.active_pane(), fresh);
        assert_eq!(layout.leaf_ids(), vec![fresh]);
    }
}
