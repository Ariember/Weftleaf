//! Pure infinite-canvas viewport, hit-testing, manipulation, and undo/redo state machine.
//!
//! Keeps all coordinate transforms, Bézier hit-testing, group containment dragging,
//! 8-handle resizing, port-to-port edge wiring, marquee selection, and snapshot undo/redo
//! cleanly separated from GPUI rendering so everything can be unit-tested deterministically.

use std::collections::{HashMap, HashSet};

use weftleaf_core::{
    BufferRevision, CanvasDocument, CanvasEdge, CanvasNode, CanvasNodeKind, CanvasPoint,
    DocumentReadMode, EdgeEnd, EdgeSide, OpenedDocument, OperationId, SourceId, SourceRevision,
    TextEncodingInfo, VaultId, generate_canvas_id,
};

use crate::view_models::{ExternalChangeNotice, SaveState};

pub const MIN_CANVAS_ZOOM: f64 = 0.15;
pub const MAX_CANVAS_ZOOM: f64 = 3.0;
pub const DEFAULT_GRID_STEP: f64 = 20.0;
pub const MAX_UNDO_HISTORY: usize = 100;

/// 2D infinite canvas camera (`center_x`, `center_y` in world coordinates, `zoom` multiplier).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasCamera {
    pub center_x: f64,
    pub center_y: f64,
    pub zoom: f64,
}

impl Default for CanvasCamera {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_y: 0.0,
            zoom: 1.0,
        }
    }
}

impl CanvasCamera {
    pub fn world_to_screen(&self, wx: f64, wy: f64, vw: f32, vh: f32) -> (f32, f32) {
        let sx = (wx - self.center_x) * self.zoom + (vw as f64) * 0.5;
        let sy = (wy - self.center_y) * self.zoom + (vh as f64) * 0.5;
        (sx as f32, sy as f32)
    }

    pub fn screen_to_world(&self, sx: f32, sy: f32, vw: f32, vh: f32) -> (f64, f64) {
        let wx = ((sx as f64) - (vw as f64) * 0.5) / self.zoom + self.center_x;
        let wy = ((sy as f64) - (vh as f64) * 0.5) / self.zoom + self.center_y;
        (wx, wy)
    }

    pub fn zoom_at_screen_point(&mut self, factor: f64, sx: f32, sy: f32, vw: f32, vh: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let (wx_before, wy_before) = self.screen_to_world(sx, sy, vw, vh);
        self.zoom = (self.zoom * factor).clamp(MIN_CANVAS_ZOOM, MAX_CANVAS_ZOOM);
        let (wx_after, wy_after) = self.screen_to_world(sx, sy, vw, vh);
        self.center_x += wx_before - wx_after;
        self.center_y += wy_before - wy_after;
    }

    pub fn fit_bounds(&mut self, min_x: f64, min_y: f64, max_x: f64, max_y: f64, vw: f32, vh: f32) {
        let vw = (vw as f64).max(160.0);
        let vh = (vh as f64).max(120.0);
        self.center_x = (min_x + max_x) * 0.5;
        self.center_y = (min_y + max_y) * 0.5;
        let span_x = (max_x - min_x).max(200.0);
        let span_y = (max_y - min_y).max(140.0);
        let pad_x = (vw * 0.14).clamp(64.0, 140.0);
        let pad_y = (vh * 0.16).clamp(64.0, 140.0);
        let avail_w = (vw - pad_x * 2.0).max(80.0);
        let avail_h = (vh - pad_y * 2.0).max(80.0);
        self.zoom = (avail_w / span_x).min(avail_h / span_y).clamp(0.22, 1.15);
    }
}

/// 8-directional resize handle on a selected node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResizeHandle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

impl ResizeHandle {
    pub const ALL: [Self; 8] = [
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
    ];

    /// World position of this handle on `node`.
    pub fn world_pos(self, node: &CanvasNode) -> (f64, f64) {
        let mid_x = node.x + node.width * 0.5;
        let mid_y = node.y + node.height * 0.5;
        match self {
            Self::NorthWest => (node.x, node.y),
            Self::North => (mid_x, node.y),
            Self::NorthEast => (node.x + node.width, node.y),
            Self::East => (node.x + node.width, mid_y),
            Self::SouthEast => (node.x + node.width, node.y + node.height),
            Self::South => (mid_x, node.y + node.height),
            Self::SouthWest => (node.x, node.y + node.height),
            Self::West => (node.x, mid_y),
        }
    }
}

/// Which endpoint of a canvas edge is hovered or being reconnected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeEndpointKind {
    From,
    To,
}

/// Active pointer gesture inside the canvas viewport.
#[derive(Debug, Clone, Default)]
pub enum CanvasDragMode {
    #[default]
    None,
    Pan {
        start_sx: f32,
        start_sy: f32,
        orig_cx: f64,
        orig_cy: f64,
        moved: bool,
    },
    MoveNodes {
        start_wx: f64,
        start_wy: f64,
        originals: Vec<(String, f64, f64)>,
        snapshot_before: CanvasDocument,
        moved: bool,
    },
    ResizeNode {
        node_id: String,
        handle: ResizeHandle,
        start_wx: f64,
        start_wy: f64,
        orig_x: f64,
        orig_y: f64,
        orig_w: f64,
        orig_h: f64,
        snapshot_before: CanvasDocument,
        moved: bool,
    },
    ConnectEdge {
        from_node: String,
        from_side: EdgeSide,
        start_sx: f32,
        start_sy: f32,
        cursor_sx: f32,
        cursor_sy: f32,
        cursor_wx: f64,
        cursor_wy: f64,
        snap_target: Option<(String, EdgeSide)>,
    },
    ReconnectEdge {
        edge_id: String,
        end: EdgeEndpointKind,
        start_sx: f32,
        start_sy: f32,
        cursor_wx: f64,
        cursor_wy: f64,
        snap_target: Option<(String, EdgeSide)>,
        snapshot_before: CanvasDocument,
        moved: bool,
    },
    Marquee {
        start_sx: f32,
        start_sy: f32,
        cur_sx: f32,
        cur_sy: f32,
        additive: bool,
        base_selection: HashSet<String>,
    },
}

/// Hit test result for a screen-space pointer location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasHit {
    ResizeHandle(String, ResizeHandle),
    EdgeEndpoint(String, EdgeEndpointKind),
    Port(String, EdgeSide),
    Node(String),
    Edge(String),
    Background,
}

/// Cubic Bézier control points `(p0, c1, c2, p3)` in world space.
pub type CubicBezierPoints = ((f64, f64), (f64, f64), (f64, f64), (f64, f64));

/// Computes cubic Bézier control points `(p0, c1, c2, p3)` in world space for an edge.
pub fn compute_edge_bezier(
    p0: (f64, f64),
    from_side: EdgeSide,
    p3: (f64, f64),
    to_side: EdgeSide,
) -> CubicBezierPoints {
    let dx = p3.0 - p0.0;
    let dy = p3.1 - p0.1;
    let dist = (dx * dx + dy * dy).sqrt();
    let offset = (dist * 0.36).clamp(44.0, 220.0);
    let (fnx, fny) = from_side.normal();
    let (tnx, tny) = to_side.normal();
    let c1 = (p0.0 + fnx * offset, p0.1 + fny * offset);
    let c2 = (p3.0 + tnx * offset, p3.1 + tny * offset);
    (p0, c1, c2, p3)
}

/// Resolves cubic Bézier control points for any valid attached or dangling edge.
pub fn resolve_edge_bezier(doc: &CanvasDocument, edge: &CanvasEdge) -> Option<CubicBezierPoints> {
    let ep = doc.resolve_edge_endpoints(edge)?;
    Some(compute_edge_bezier(
        ep.from_pos,
        ep.from_side,
        ep.to_pos,
        ep.to_side,
    ))
}

/// Evaluates a cubic Bézier curve at parameter `t` in `[0.0, 1.0]`.
pub fn eval_cubic_bezier(
    p0: (f64, f64),
    c1: (f64, f64),
    c2: (f64, f64),
    p3: (f64, f64),
    t: f64,
) -> (f64, f64) {
    let u = 1.0 - t;
    let uu = u * u;
    let uuu = uu * u;
    let tt = t * t;
    let ttt = tt * t;
    let x = uuu * p0.0 + 3.0 * uu * t * c1.0 + 3.0 * u * tt * c2.0 + ttt * p3.0;
    let y = uuu * p0.1 + 3.0 * uu * t * c1.1 + 3.0 * u * tt * c2.1 + ttt * p3.1;
    (x, y)
}

/// Minimum squared distance from point `(px, py)` to segment `a`–`b`.
fn dist_sq_to_segment(px: f64, py: f64, a: (f64, f64), b: (f64, f64)) -> f64 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-6 {
        let dx = px - a.0;
        let dy = py - a.1;
        return dx * dx + dy * dy;
    }
    let t = (((px - a.0) * abx + (py - a.1) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = a.0 + abx * t;
    let cy = a.1 + aby * t;
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy
}

/// Complete per-tab session state for an opened `.canvas` file.
#[derive(Clone)]
pub struct CanvasSession {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub base_revision: SourceRevision,
    pub encoding: TextEncodingInfo,
    pub read_mode: DocumentReadMode,
    pub buffer_revision: BufferRevision,
    pub dirty: bool,
    pub save_state: SaveState,
    pub external_notice: Option<ExternalChangeNotice>,
    pub pending_operation_id: Option<OperationId>,

    pub doc: CanvasDocument,
    pub camera: CanvasCamera,
    pub needs_initial_fit: bool,
    pub snap_to_grid: bool,
    pub grid_step: f64,

    pub selected_nodes: HashSet<String>,
    pub selected_edge: Option<String>,
    pub hovered_node: Option<String>,
    pub hovered_port: Option<(String, EdgeSide)>,
    pub hovered_edge: Option<String>,
    pub hovered_edge_endpoint: Option<(String, EdgeEndpointKind)>,
    pub hovered_handle: Option<ResizeHandle>,
    pub drag: CanvasDragMode,

    /// Cached Markdown/text preview snippets for `file` cards (vault-relative path -> snippet).
    pub file_snippets: HashMap<String, String>,

    undo_stack: Vec<CanvasDocument>,
    redo_stack: Vec<CanvasDocument>,
}

impl CanvasSession {
    pub fn from_opened(opened: OpenedDocument, doc: CanvasDocument) -> Self {
        let has_nodes = !doc.nodes.is_empty();
        Self {
            vault_id: opened.vault_id,
            source_id: opened.source_id,
            relative_path: opened.relative_path,
            base_revision: opened.revision,
            encoding: opened.encoding,
            read_mode: opened.read_mode,
            buffer_revision: BufferRevision::new(1),
            dirty: false,
            save_state: SaveState::Saved,
            external_notice: None,
            pending_operation_id: None,
            doc,
            camera: CanvasCamera::default(),
            needs_initial_fit: has_nodes,
            snap_to_grid: true,
            grid_step: DEFAULT_GRID_STEP,
            selected_nodes: HashSet::new(),
            selected_edge: None,
            hovered_node: None,
            hovered_port: None,
            hovered_edge: None,
            hovered_edge_endpoint: None,
            hovered_handle: None,
            drag: CanvasDragMode::None,
            file_snippets: HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn is_readonly(&self) -> bool {
        self.read_mode != DocumentReadMode::Editable
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn single_selected_node_id(&self) -> Option<&str> {
        if self.selected_nodes.len() == 1 {
            self.selected_nodes.iter().next().map(String::as_str)
        } else {
            None
        }
    }

    pub fn snap(&self, v: f64) -> f64 {
        if self.snap_to_grid && self.grid_step > 0.0 {
            (v / self.grid_step).round() * self.grid_step
        } else {
            v.round()
        }
    }

    fn record_mutation(&mut self, before: CanvasDocument) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(before);
        self.redo_stack.clear();
        self.mark_dirty();
    }

    pub fn mark_dirty(&mut self) {
        self.buffer_revision = self.buffer_revision.next();
        self.dirty = true;
        if !matches!(self.save_state, SaveState::Saving) {
            self.save_state = SaveState::Unsaved;
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.doc, prev);
        self.redo_stack.push(current);
        self.prune_selection();
        self.mark_dirty();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.doc, next);
        self.undo_stack.push(current);
        self.prune_selection();
        self.mark_dirty();
        true
    }

    fn prune_selection(&mut self) {
        let valid_ids: HashSet<&str> = self.doc.nodes.iter().map(|n| n.id.as_str()).collect();
        self.selected_nodes
            .retain(|id| valid_ids.contains(id.as_str()));
        if let Some(edge_id) = &self.selected_edge
            && self.doc.edge(edge_id).is_none()
        {
            self.selected_edge = None;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_nodes.clear();
        self.selected_edge = None;
    }

    pub fn select_all(&mut self) {
        self.selected_edge = None;
        self.selected_nodes = self.doc.nodes.iter().map(|n| n.id.clone()).collect();
    }

    pub fn select_single_node(&mut self, id: String) {
        self.selected_edge = None;
        self.selected_nodes.clear();
        self.selected_nodes.insert(id);
    }

    pub fn toggle_node_selection(&mut self, id: &str) {
        self.selected_edge = None;
        if !self.selected_nodes.remove(id) {
            self.selected_nodes.insert(id.to_string());
        }
    }

    pub fn select_edge(&mut self, id: String) {
        self.selected_nodes.clear();
        self.selected_edge = Some(id);
    }

    /// Adds a new text card centered at `(wx, wy)` and selects it. Returns its ID.
    pub fn add_text_card(&mut self, wx: f64, wy: f64) -> String {
        let before = self.doc.clone();
        let w = 260.0;
        let h = 140.0;
        let x = self.snap(wx - w * 0.5);
        let y = self.snap(wy - h * 0.5);
        let node = CanvasNode::new_text(x, y, w, h, "");
        let id = node.id.clone();
        self.doc.nodes.push(node);
        self.select_single_node(id.clone());
        self.record_mutation(before);
        id
    }

    /// Adds a new vault file card centered at `(wx, wy)` and selects it. Returns its ID.
    pub fn add_file_card(&mut self, wx: f64, wy: f64, file_path: String) -> String {
        let before = self.doc.clone();
        let w = 280.0;
        let h = 200.0;
        let x = self.snap(wx - w * 0.5);
        let y = self.snap(wy - h * 0.5);
        let node = CanvasNode::new_file(x, y, w, h, file_path, None);
        let id = node.id.clone();
        self.doc.nodes.push(node);
        self.select_single_node(id.clone());
        self.record_mutation(before);
        id
    }

    /// Adds a new web link card centered at `(wx, wy)` and selects it. Returns its ID.
    pub fn add_link_card(&mut self, wx: f64, wy: f64, url: String) -> String {
        let before = self.doc.clone();
        let w = 280.0;
        let h = 100.0;
        let x = self.snap(wx - w * 0.5);
        let y = self.snap(wy - h * 0.5);
        let node = CanvasNode::new_link(x, y, w, h, url);
        let id = node.id.clone();
        self.doc.nodes.push(node);
        self.select_single_node(id.clone());
        self.record_mutation(before);
        id
    }

    /// Adds a new group container centered at `(wx, wy)` (or wrapping currently selected nodes!).
    pub fn add_group(&mut self, wx: f64, wy: f64) -> String {
        let before = self.doc.clone();
        let (x, y, w, h) = if !self.selected_nodes.is_empty() {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for node in &self.doc.nodes {
                if self.selected_nodes.contains(&node.id) {
                    min_x = min_x.min(node.x);
                    min_y = min_y.min(node.y);
                    max_x = max_x.max(node.x + node.width);
                    max_y = max_y.max(node.y + node.height);
                }
            }
            if min_x.is_finite() {
                let pad = 32.0;
                (
                    self.snap(min_x - pad),
                    self.snap(min_y - pad - 16.0),
                    self.snap((max_x - min_x + pad * 2.0).max(240.0)),
                    self.snap((max_y - min_y + pad * 2.0 + 16.0).max(160.0)),
                )
            } else {
                let w = 420.0;
                let h = 280.0;
                (self.snap(wx - w * 0.5), self.snap(wy - h * 0.5), w, h)
            }
        } else {
            let w = 420.0;
            let h = 280.0;
            (self.snap(wx - w * 0.5), self.snap(wy - h * 0.5), w, h)
        };
        let node = CanvasNode::new_group(x, y, w, h, "分组");
        let id = node.id.clone();
        // Insert groups before non-group nodes so z-order stays natural.
        let insert_idx = self
            .doc
            .nodes
            .iter()
            .position(|n| !n.is_group())
            .unwrap_or(self.doc.nodes.len());
        self.doc.nodes.insert(insert_idx, node);
        self.select_single_node(id.clone());
        self.record_mutation(before);
        id
    }

    pub fn update_node_text(&mut self, node_id: &str, new_text: String) -> bool {
        let changed = self
            .doc
            .node(node_id)
            .is_some_and(|n| matches!(&n.kind, CanvasNodeKind::Text { text } if *text != new_text));
        if !changed {
            return false;
        }
        let before = self.doc.clone();
        if let Some(node) = self.doc.node_mut(node_id)
            && let CanvasNodeKind::Text { text } = &mut node.kind
        {
            *text = new_text;
        }
        self.record_mutation(before);
        true
    }

    pub fn update_group_label(&mut self, node_id: &str, new_label: String) -> bool {
        let trimmed = new_label.trim().to_string();
        let next = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        let changed = self.doc.node(node_id).is_some_and(
            |n| matches!(&n.kind, CanvasNodeKind::Group { label, .. } if *label != next),
        );
        if !changed {
            return false;
        }
        let before = self.doc.clone();
        if let Some(node) = self.doc.node_mut(node_id)
            && let CanvasNodeKind::Group { label, .. } = &mut node.kind
        {
            *label = next;
        }
        self.record_mutation(before);
        true
    }

    pub fn update_link_url(&mut self, node_id: &str, new_url: String) -> bool {
        let trimmed = new_url.trim().to_string();
        let changed = self
            .doc
            .node(node_id)
            .is_some_and(|n| matches!(&n.kind, CanvasNodeKind::Link { url } if *url != trimmed));
        if !changed {
            return false;
        }
        let before = self.doc.clone();
        if let Some(node) = self.doc.node_mut(node_id)
            && let CanvasNodeKind::Link { url } = &mut node.kind
        {
            *url = trimmed;
        }
        self.record_mutation(before);
        true
    }

    pub fn update_edge_label(&mut self, edge_id: &str, new_label: String) -> bool {
        let trimmed = new_label.trim().to_string();
        let next = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        let changed = self.doc.edge(edge_id).is_some_and(|e| e.label != next);
        if !changed {
            return false;
        }
        let before = self.doc.clone();
        if let Some(edge) = self.doc.edge_mut(edge_id) {
            edge.label = next;
        }
        self.record_mutation(before);
        true
    }

    pub fn set_selection_color(&mut self, color: Option<String>) -> bool {
        if !self.selected_nodes.is_empty() {
            let before = self.doc.clone();
            let mut changed = false;
            for node in &mut self.doc.nodes {
                if self.selected_nodes.contains(&node.id) && node.color != color {
                    node.color = color.clone();
                    changed = true;
                }
            }
            if changed {
                self.record_mutation(before);
            }
            return changed;
        }
        if let Some(edge_id) = self.selected_edge.clone() {
            let before = self.doc.clone();
            let mut changed = false;
            if let Some(edge) = self.doc.edge_mut(&edge_id)
                && edge.color != color
            {
                edge.color = color;
                changed = true;
            }
            if changed {
                self.record_mutation(before);
            }
            return changed;
        }
        false
    }

    /// Cycles arrow style on the selected edge: `->` -> `<->` -> `--` -> `<-` -> `->`.
    pub fn cycle_selected_edge_arrows(&mut self) -> bool {
        let Some(edge_id) = self.selected_edge.clone() else {
            return false;
        };
        let before = self.doc.clone();
        if let Some(edge) = self.doc.edge_mut(&edge_id) {
            let (next_from, next_to) = match (edge.effective_from_end(), edge.effective_to_end()) {
                (EdgeEnd::None, EdgeEnd::Arrow) => (EdgeEnd::Arrow, EdgeEnd::Arrow),
                (EdgeEnd::Arrow, EdgeEnd::Arrow) => (EdgeEnd::None, EdgeEnd::None),
                (EdgeEnd::None, EdgeEnd::None) => (EdgeEnd::Arrow, EdgeEnd::None),
                (EdgeEnd::Arrow, EdgeEnd::None) => (EdgeEnd::None, EdgeEnd::Arrow),
            };
            edge.from_end = Some(next_from);
            edge.to_end = Some(next_to);
            self.record_mutation(before);
            return true;
        }
        false
    }

    pub fn delete_selection(&mut self) -> bool {
        if !self.selected_nodes.is_empty() {
            let before = self.doc.clone();
            let doomed = self.selected_nodes.clone();
            self.doc.nodes.retain(|n| !doomed.contains(&n.id));
            self.doc.edges.retain(|e| {
                !e.from_node.as_deref().is_some_and(|id| doomed.contains(id))
                    && !e.to_node.as_deref().is_some_and(|id| doomed.contains(id))
            });
            self.selected_nodes.clear();
            self.selected_edge = None;
            self.record_mutation(before);
            return true;
        }
        if let Some(edge_id) = self.selected_edge.take() {
            let before = self.doc.clone();
            let len_before = self.doc.edges.len();
            self.doc.edges.retain(|e| e.id != edge_id);
            if self.doc.edges.len() != len_before {
                self.record_mutation(before);
                return true;
            }
        }
        false
    }

    /// Duplicates currently selected nodes (and internal edges between them), shifting by `(28, 28)`.
    pub fn duplicate_selection(&mut self) -> bool {
        if self.selected_nodes.is_empty() {
            return false;
        }
        let before = self.doc.clone();
        let mut id_map = HashMap::new();
        let mut new_nodes = Vec::new();
        for node in &self.doc.nodes {
            if self.selected_nodes.contains(&node.id) {
                let mut cloned = node.clone();
                let new_id = generate_canvas_id();
                id_map.insert(node.id.clone(), new_id.clone());
                cloned.id = new_id;
                cloned.x = self.snap(cloned.x + 40.0);
                cloned.y = self.snap(cloned.y + 40.0);
                new_nodes.push(cloned);
            }
        }
        let mut new_edges = Vec::new();
        for edge in &self.doc.edges {
            match (&edge.from_node, &edge.to_node) {
                (Some(from_id), Some(to_id)) => {
                    if let (Some(new_from), Some(new_to)) = (id_map.get(from_id), id_map.get(to_id))
                    {
                        let mut cloned = edge.clone();
                        cloned.id = generate_canvas_id();
                        cloned.from_node = Some(new_from.clone());
                        cloned.to_node = Some(new_to.clone());
                        new_edges.push(cloned);
                    }
                }
                (Some(from_id), None) => {
                    if let Some(new_from) = id_map.get(from_id) {
                        let mut cloned = edge.clone();
                        cloned.id = generate_canvas_id();
                        cloned.from_node = Some(new_from.clone());
                        if let Some(pt) = cloned.to_point {
                            cloned.to_point = Some(CanvasPoint::new(
                                self.snap(pt.x + 40.0),
                                self.snap(pt.y + 40.0),
                            ));
                        }
                        new_edges.push(cloned);
                    }
                }
                (None, Some(to_id)) => {
                    if let Some(new_to) = id_map.get(to_id) {
                        let mut cloned = edge.clone();
                        cloned.id = generate_canvas_id();
                        cloned.to_node = Some(new_to.clone());
                        if let Some(pt) = cloned.from_point {
                            cloned.from_point = Some(CanvasPoint::new(
                                self.snap(pt.x + 40.0),
                                self.snap(pt.y + 40.0),
                            ));
                        }
                        new_edges.push(cloned);
                    }
                }
                (None, None) => {}
            }
        }
        self.selected_nodes = new_nodes.iter().map(|n| n.id.clone()).collect();
        self.selected_edge = None;
        self.doc.nodes.extend(new_nodes);
        self.doc.edges.extend(new_edges);
        self.record_mutation(before);
        true
    }

    pub fn bring_selection_to_front(&mut self) -> bool {
        if self.selected_nodes.is_empty() {
            return false;
        }
        let before = self.doc.clone();
        let (mut rest, mut picked): (Vec<_>, Vec<_>) = self
            .doc
            .nodes
            .drain(..)
            .partition(|n| !self.selected_nodes.contains(&n.id));
        rest.append(&mut picked);
        self.doc.nodes = rest;
        if self.doc.nodes != before.nodes {
            self.record_mutation(before);
            true
        } else {
            false
        }
    }

    pub fn send_selection_to_back(&mut self) -> bool {
        if self.selected_nodes.is_empty() {
            return false;
        }
        let before = self.doc.clone();
        let (mut picked, mut rest): (Vec<_>, Vec<_>) = self
            .doc
            .nodes
            .drain(..)
            .partition(|n| self.selected_nodes.contains(&n.id));
        picked.append(&mut rest);
        self.doc.nodes = picked;
        if self.doc.nodes != before.nodes {
            self.record_mutation(before);
            true
        } else {
            false
        }
    }

    pub fn add_edge(
        &mut self,
        from_node: String,
        from_side: EdgeSide,
        to_node: String,
        to_side: EdgeSide,
    ) -> Option<String> {
        if from_node == to_node {
            return None;
        }
        if self.doc.node(&from_node).is_none() || self.doc.node(&to_node).is_none() {
            return None;
        }
        // Avoid exact duplicate edge between identical ports.
        if self.doc.edges.iter().any(|e| {
            e.from_node.as_deref() == Some(from_node.as_str())
                && e.to_node.as_deref() == Some(to_node.as_str())
                && e.from_side == Some(from_side)
                && e.to_side == Some(to_side)
        }) {
            return None;
        }
        let before = self.doc.clone();
        let edge = CanvasEdge::new(from_node, from_side, to_node, to_side);
        let id = edge.id.clone();
        self.doc.edges.push(edge);
        self.select_edge(id.clone());
        self.record_mutation(before);
        Some(id)
    }

    /// Adds a dangling edge starting from a node port and pointing to a free world coordinate.
    pub fn add_free_edge(
        &mut self,
        from_node: String,
        from_side: EdgeSide,
        to_wx: f64,
        to_wy: f64,
    ) -> Option<String> {
        self.doc.node(&from_node)?;
        let to_point = CanvasPoint::new(self.snap(to_wx), self.snap(to_wy));
        let before = self.doc.clone();
        let edge = CanvasEdge::new_to_point(from_node, from_side, to_point);
        let id = edge.id.clone();
        self.doc.edges.push(edge);
        self.select_edge(id.clone());
        self.record_mutation(before);
        Some(id)
    }

    pub fn fit_to_content(&mut self, vw: f32, vh: f32) {
        if let Some((min_x, min_y, max_x, max_y)) = self.doc.content_bounds() {
            self.camera.fit_bounds(min_x, min_y, max_x, max_y, vw, vh);
        } else {
            self.camera = CanvasCamera::default();
        }
        self.needs_initial_fit = false;
    }

    /// Hit-tests interactive elements at viewport-local `(sx, sy)`.
    pub fn hit_test(&self, sx: f32, sy: f32, vw: f32, vh: f32) -> CanvasHit {
        // 1. Single-selected node resize handles (topmost interactive controls).
        if let Some(sel_id) = self.single_selected_node_id()
            && let Some(node) = self.doc.node(sel_id)
        {
            for handle in ResizeHandle::ALL {
                let (hwx, hwy) = handle.world_pos(node);
                let (hsx, hsy) = self.camera.world_to_screen(hwx, hwy, vw, vh);
                let dx = sx - hsx;
                let dy = sy - hsy;
                if dx * dx + dy * dy <= 7.5 * 7.5 {
                    return CanvasHit::ResizeHandle(node.id.clone(), handle);
                }
            }
        }

        // 1b. Selected edge draggable endpoint handles (to-end prioritized so arrowhead tip is easy to grab).
        if let Some(edge_id) = &self.selected_edge
            && let Some(edge) = self.doc.edge(edge_id)
            && let Some(ep) = self.doc.resolve_edge_endpoints(edge)
        {
            for (kind, pos) in [
                (EdgeEndpointKind::To, ep.to_pos),
                (EdgeEndpointKind::From, ep.from_pos),
            ] {
                let (esx, esy) = self.camera.world_to_screen(pos.0, pos.1, vw, vh);
                let dx = sx - esx;
                let dy = sy - esy;
                if dx * dx + dy * dy <= 9.0 * 9.0 {
                    return CanvasHit::EdgeEndpoint(edge.id.clone(), kind);
                }
            }
        }

        // 2. Port handles on hovered or selected nodes (Obsidian-style side connector dots).
        let mut port_candidates: Vec<&CanvasNode> = Vec::new();
        if let Some(hid) = &self.hovered_node
            && let Some(n) = self.doc.node(hid)
        {
            port_candidates.push(n);
        }
        for sid in &self.selected_nodes {
            if self.hovered_node.as_deref() != Some(sid.as_str())
                && let Some(n) = self.doc.node(sid)
            {
                port_candidates.push(n);
            }
        }
        for node in port_candidates {
            for side in EdgeSide::ALL {
                let (awx, awy) = node.anchor_point(side);
                let (asx, asy) = self.camera.world_to_screen(awx, awy, vw, vh);
                let (nx, ny) = side.normal();
                // Port dot sits slightly outside the node edge (+10px outward) so it doesn't fight resize handles.
                let px = asx + (nx as f32) * 10.0;
                let py = asy + (ny as f32) * 10.0;
                let dx = sx - px;
                let dy = sy - py;
                if dx * dx + dy * dy <= 9.0 * 9.0 {
                    return CanvasHit::Port(node.id.clone(), side);
                }
            }
        }

        let (wx, wy) = self.camera.screen_to_world(sx, sy, vw, vh);

        // 3. Non-group cards (topmost first).
        for node in self.doc.nodes.iter().rev() {
            if !node.is_group() && node.contains_point(wx, wy) {
                return CanvasHit::Node(node.id.clone());
            }
        }

        // 4. Edges (screen-space tolerance ~8px, covering both node-to-node and dangling edges).
        let edge_tol_sq = 8.5_f64 * 8.5_f64;
        for edge in self.doc.edges.iter().rev() {
            let Some((p0, c1, c2, p3)) = resolve_edge_bezier(&self.doc, edge) else {
                continue;
            };
            let to_scr = |pt: (f64, f64)| -> (f64, f64) {
                let (x, y) = self.camera.world_to_screen(pt.0, pt.1, vw, vh);
                (x as f64, y as f64)
            };
            let mut prev = to_scr(p0);
            let steps = 20;
            for i in 1..=steps {
                let t = (i as f64) / (steps as f64);
                let cur = to_scr(eval_cubic_bezier(p0, c1, c2, p3, t));
                if dist_sq_to_segment(sx as f64, sy as f64, prev, cur) <= edge_tol_sq {
                    return CanvasHit::Edge(edge.id.clone());
                }
                prev = cur;
            }
        }

        // 5. Group containers (topmost first, including their floating title tab just above y).
        for node in self.doc.nodes.iter().rev() {
            if node.is_group() {
                let header_h = 26.0 / self.camera.zoom.max(0.4);
                let in_body = node.contains_point(wx, wy);
                let in_label = wx >= node.x
                    && wx <= node.x + node.width.min(260.0)
                    && wy >= node.y - header_h
                    && wy <= node.y;
                if in_body || in_label {
                    return CanvasHit::Node(node.id.clone());
                }
            }
        }

        CanvasHit::Background
    }

    /// Finds the nearest snap port on any node other than `exclude_node` within screen radius.
    pub fn find_snap_port(
        &self,
        exclude_node: Option<&str>,
        sx: f32,
        sy: f32,
        vw: f32,
        vh: f32,
    ) -> Option<(String, EdgeSide)> {
        let mut best: Option<(f32, String, EdgeSide)> = None;
        let max_dist_sq = 32.0 * 32.0;
        let (wx, wy) = self.camera.screen_to_world(sx, sy, vw, vh);

        for node in self.doc.nodes.iter().rev() {
            if exclude_node == Some(node.id.as_str()) {
                continue;
            }
            let inside = node.contains_point(wx, wy);
            for side in EdgeSide::ALL {
                let (awx, awy) = node.anchor_point(side);
                let (asx, asy) = self.camera.world_to_screen(awx, awy, vw, vh);
                let dx = sx - asx;
                let dy = sy - asy;
                let dsq = dx * dx + dy * dy;
                if (inside || dsq <= max_dist_sq) && best.as_ref().is_none_or(|(b, _, _)| dsq < *b)
                {
                    best = Some((dsq, node.id.clone(), side));
                }
            }
        }
        best.map(|(_, id, side)| (id, side))
    }

    /// Begins a left-mouse interaction at `(sx, sy)`.
    pub fn on_left_mouse_down(
        &mut self,
        sx: f32,
        sy: f32,
        vw: f32,
        vh: f32,
        shift: bool,
        space_pan: bool,
    ) {
        if space_pan {
            self.drag = CanvasDragMode::Pan {
                start_sx: sx,
                start_sy: sy,
                orig_cx: self.camera.center_x,
                orig_cy: self.camera.center_y,
                moved: false,
            };
            return;
        }

        let (wx, wy) = self.camera.screen_to_world(sx, sy, vw, vh);
        match self.hit_test(sx, sy, vw, vh) {
            CanvasHit::ResizeHandle(node_id, handle) if !self.is_readonly() => {
                if let Some(node) = self.doc.node(&node_id).cloned() {
                    self.drag = CanvasDragMode::ResizeNode {
                        node_id,
                        handle,
                        start_wx: wx,
                        start_wy: wy,
                        orig_x: node.x,
                        orig_y: node.y,
                        orig_w: node.width,
                        orig_h: node.height,
                        snapshot_before: self.doc.clone(),
                        moved: false,
                    };
                }
            }
            CanvasHit::EdgeEndpoint(edge_id, end) if !self.is_readonly() => {
                self.select_edge(edge_id.clone());
                self.drag = CanvasDragMode::ReconnectEdge {
                    edge_id,
                    end,
                    start_sx: sx,
                    start_sy: sy,
                    cursor_wx: wx,
                    cursor_wy: wy,
                    snap_target: None,
                    snapshot_before: self.doc.clone(),
                    moved: false,
                };
            }
            CanvasHit::Port(from_node, from_side) if !self.is_readonly() => {
                self.drag = CanvasDragMode::ConnectEdge {
                    from_node,
                    from_side,
                    start_sx: sx,
                    start_sy: sy,
                    cursor_sx: sx,
                    cursor_sy: sy,
                    cursor_wx: wx,
                    cursor_wy: wy,
                    snap_target: None,
                };
            }
            CanvasHit::Node(node_id) => {
                if shift {
                    self.toggle_node_selection(&node_id);
                } else if !self.selected_nodes.contains(&node_id) {
                    self.select_single_node(node_id);
                }
                if !self.is_readonly() && !self.selected_nodes.is_empty() {
                    // Collect all selected nodes PLUS any non-selected nodes contained inside a selected Group.
                    let mut move_ids: HashSet<String> = self.selected_nodes.clone();
                    let selected_groups: Vec<CanvasNode> = self
                        .doc
                        .nodes
                        .iter()
                        .filter(|n| n.is_group() && self.selected_nodes.contains(&n.id))
                        .cloned()
                        .collect();
                    for group in &selected_groups {
                        for other in &self.doc.nodes {
                            if group.visually_contains(other) {
                                move_ids.insert(other.id.clone());
                            }
                        }
                    }
                    let originals: Vec<(String, f64, f64)> = self
                        .doc
                        .nodes
                        .iter()
                        .filter(|n| move_ids.contains(&n.id))
                        .map(|n| (n.id.clone(), n.x, n.y))
                        .collect();
                    self.drag = CanvasDragMode::MoveNodes {
                        start_wx: wx,
                        start_wy: wy,
                        originals,
                        snapshot_before: self.doc.clone(),
                        moved: false,
                    };
                }
            }
            CanvasHit::Edge(edge_id) => {
                self.select_edge(edge_id);
                self.drag = CanvasDragMode::None;
            }
            CanvasHit::Background
            | CanvasHit::ResizeHandle(_, _)
            | CanvasHit::EdgeEndpoint(_, _)
            | CanvasHit::Port(_, _) => {
                if shift {
                    let base_selection = self.selected_nodes.clone();
                    self.drag = CanvasDragMode::Marquee {
                        start_sx: sx,
                        start_sy: sy,
                        cur_sx: sx,
                        cur_sy: sy,
                        additive: true,
                        base_selection,
                    };
                } else {
                    self.clear_selection();
                    self.drag = CanvasDragMode::Pan {
                        start_sx: sx,
                        start_sy: sy,
                        orig_cx: self.camera.center_x,
                        orig_cy: self.camera.center_y,
                        moved: false,
                    };
                }
            }
        }
    }

    pub fn on_middle_mouse_down(&mut self, sx: f32, sy: f32) {
        self.drag = CanvasDragMode::Pan {
            start_sx: sx,
            start_sy: sy,
            orig_cx: self.camera.center_x,
            orig_cy: self.camera.center_y,
            moved: false,
        };
    }

    /// Updates active drag or hover highlights on pointer move. Returns `true` if view needs repaint.
    pub fn on_mouse_move(&mut self, sx: f32, sy: f32, vw: f32, vh: f32) -> bool {
        let (wx, wy) = self.camera.screen_to_world(sx, sy, vw, vh);
        if let CanvasDragMode::ConnectEdge { from_node, .. } = &self.drag {
            let from_clone = from_node.clone();
            let snap = self.find_snap_port(Some(&from_clone), sx, sy, vw, vh);
            if let CanvasDragMode::ConnectEdge {
                cursor_sx,
                cursor_sy,
                cursor_wx,
                cursor_wy,
                snap_target,
                ..
            } = &mut self.drag
            {
                *cursor_sx = sx;
                *cursor_sy = sy;
                *cursor_wx = wx;
                *cursor_wy = wy;
                *snap_target = snap;
            }
            return true;
        }
        if let CanvasDragMode::ReconnectEdge { edge_id, end, .. } = &self.drag {
            let other_node = self.doc.edge(edge_id).and_then(|edge| match end {
                EdgeEndpointKind::To => edge.from_node.clone(),
                EdgeEndpointKind::From => edge.to_node.clone(),
            });
            let snap = self.find_snap_port(other_node.as_deref(), sx, sy, vw, vh);
            if let CanvasDragMode::ReconnectEdge {
                start_sx,
                start_sy,
                cursor_wx,
                cursor_wy,
                snap_target,
                moved,
                ..
            } = &mut self.drag
            {
                if (sx - *start_sx).hypot(sy - *start_sy) >= 3.0 {
                    *moved = true;
                }
                *cursor_wx = wx;
                *cursor_wy = wy;
                *snap_target = snap;
            }
            return true;
        }
        match &mut self.drag {
            CanvasDragMode::Pan {
                start_sx,
                start_sy,
                orig_cx,
                orig_cy,
                moved,
            } => {
                let dsx = (sx - *start_sx) as f64;
                let dsy = (sy - *start_sy) as f64;
                if dsx.abs() > 2.0 || dsy.abs() > 2.0 {
                    *moved = true;
                }
                self.camera.center_x = *orig_cx - dsx / self.camera.zoom;
                self.camera.center_y = *orig_cy - dsy / self.camera.zoom;
                true
            }
            CanvasDragMode::MoveNodes {
                start_wx,
                start_wy,
                originals,
                moved,
                ..
            } => {
                let dwx = wx - *start_wx;
                let dwy = wy - *start_wy;
                if dwx.abs() > 1.5 || dwy.abs() > 1.5 {
                    *moved = true;
                }
                let snap_enabled = self.snap_to_grid && self.grid_step > 0.0;
                let step = self.grid_step;
                let snap_fn = |v: f64| {
                    if snap_enabled {
                        (v / step).round() * step
                    } else {
                        v.round()
                    }
                };
                for (id, ox, oy) in originals.iter() {
                    if let Some(node) = self.doc.node_mut(id) {
                        node.x = snap_fn(*ox + dwx);
                        node.y = snap_fn(*oy + dwy);
                    }
                }
                true
            }
            CanvasDragMode::ResizeNode {
                node_id,
                handle,
                start_wx,
                start_wy,
                orig_x,
                orig_y,
                orig_w,
                orig_h,
                moved,
                ..
            } => {
                let dwx = wx - *start_wx;
                let dwy = wy - *start_wy;
                if dwx.abs() > 1.0 || dwy.abs() > 1.0 {
                    *moved = true;
                }
                let snap_enabled = self.snap_to_grid && self.grid_step > 0.0;
                let step = self.grid_step;
                let snap_fn = |v: f64| {
                    if snap_enabled {
                        (v / step).round() * step
                    } else {
                        v.round()
                    }
                };
                if let Some(node) = self.doc.node_mut(node_id) {
                    let (min_w, min_h) = node.min_size();
                    let mut x = *orig_x;
                    let mut y = *orig_y;
                    let mut w = *orig_w;
                    let mut h = *orig_h;
                    match *handle {
                        ResizeHandle::East | ResizeHandle::NorthEast | ResizeHandle::SouthEast => {
                            w = snap_fn(*orig_w + dwx).max(min_w);
                        }
                        ResizeHandle::West | ResizeHandle::NorthWest | ResizeHandle::SouthWest => {
                            let right = *orig_x + *orig_w;
                            let next_x = snap_fn(*orig_x + dwx).min(right - min_w);
                            x = next_x;
                            w = right - next_x;
                        }
                        ResizeHandle::North | ResizeHandle::South => {}
                    }
                    match *handle {
                        ResizeHandle::South | ResizeHandle::SouthEast | ResizeHandle::SouthWest => {
                            h = snap_fn(*orig_h + dwy).max(min_h);
                        }
                        ResizeHandle::North | ResizeHandle::NorthEast | ResizeHandle::NorthWest => {
                            let bottom = *orig_y + *orig_h;
                            let next_y = snap_fn(*orig_y + dwy).min(bottom - min_h);
                            y = next_y;
                            h = bottom - next_y;
                        }
                        ResizeHandle::East | ResizeHandle::West => {}
                    }
                    node.x = x;
                    node.y = y;
                    node.width = w;
                    node.height = h;
                }
                true
            }
            CanvasDragMode::ConnectEdge { .. } | CanvasDragMode::ReconnectEdge { .. } => true,
            CanvasDragMode::Marquee {
                start_sx,
                start_sy,
                cur_sx,
                cur_sy,
                additive,
                base_selection,
            } => {
                *cur_sx = sx;
                *cur_sy = sy;
                let min_sx = start_sx.min(*cur_sx);
                let max_sx = start_sx.max(*cur_sx);
                let min_sy = start_sy.min(*cur_sy);
                let max_sy = start_sy.max(*cur_sy);
                let (w_min_x, w_min_y) = self.camera.screen_to_world(min_sx, min_sy, vw, vh);
                let (w_max_x, w_max_y) = self.camera.screen_to_world(max_sx, max_sy, vw, vh);
                let rw = (w_max_x - w_min_x).max(0.0);
                let rh = (w_max_y - w_min_y).max(0.0);
                let mut next = if *additive {
                    base_selection.clone()
                } else {
                    HashSet::new()
                };
                for node in &self.doc.nodes {
                    if node.intersects_rect(w_min_x, w_min_y, rw, rh) {
                        next.insert(node.id.clone());
                    }
                }
                self.selected_nodes = next;
                self.selected_edge = None;
                true
            }
            CanvasDragMode::None => {
                let prev_node = self.hovered_node.clone();
                let prev_port = self.hovered_port.clone();
                let prev_edge = self.hovered_edge.clone();
                let prev_edge_ep = self.hovered_edge_endpoint.clone();
                let prev_handle = self.hovered_handle;
                match self.hit_test(sx, sy, vw, vh) {
                    CanvasHit::ResizeHandle(id, h) => {
                        self.hovered_node = Some(id);
                        self.hovered_handle = Some(h);
                        self.hovered_port = None;
                        self.hovered_edge = None;
                        self.hovered_edge_endpoint = None;
                    }
                    CanvasHit::EdgeEndpoint(id, end) => {
                        self.hovered_node = None;
                        self.hovered_handle = None;
                        self.hovered_port = None;
                        self.hovered_edge = Some(id.clone());
                        self.hovered_edge_endpoint = Some((id, end));
                    }
                    CanvasHit::Port(id, side) => {
                        self.hovered_node = Some(id.clone());
                        self.hovered_port = Some((id, side));
                        self.hovered_handle = None;
                        self.hovered_edge = None;
                        self.hovered_edge_endpoint = None;
                    }
                    CanvasHit::Node(id) => {
                        self.hovered_node = Some(id);
                        self.hovered_port = None;
                        self.hovered_handle = None;
                        self.hovered_edge = None;
                        self.hovered_edge_endpoint = None;
                    }
                    CanvasHit::Edge(id) => {
                        self.hovered_node = None;
                        self.hovered_port = None;
                        self.hovered_handle = None;
                        self.hovered_edge = Some(id);
                        self.hovered_edge_endpoint = None;
                    }
                    CanvasHit::Background => {
                        self.hovered_node = None;
                        self.hovered_port = None;
                        self.hovered_handle = None;
                        self.hovered_edge = None;
                        self.hovered_edge_endpoint = None;
                    }
                }
                self.hovered_node != prev_node
                    || self.hovered_port != prev_port
                    || self.hovered_edge != prev_edge
                    || self.hovered_edge_endpoint != prev_edge_ep
                    || self.hovered_handle != prev_handle
            }
        }
    }

    /// Completes any active drag gesture. Returns `true` if the canvas document was mutated.
    pub fn on_mouse_up(&mut self) -> bool {
        let drag = std::mem::take(&mut self.drag);
        match drag {
            CanvasDragMode::MoveNodes {
                snapshot_before,
                moved,
                ..
            }
            | CanvasDragMode::ResizeNode {
                snapshot_before,
                moved,
                ..
            } => {
                if moved && self.doc != snapshot_before {
                    self.record_mutation(snapshot_before);
                    true
                } else {
                    false
                }
            }
            CanvasDragMode::ConnectEdge {
                from_node,
                from_side,
                start_sx,
                start_sy,
                cursor_sx,
                cursor_sy,
                cursor_wx,
                cursor_wy,
                snap_target,
            } => {
                if let Some((to_node, to_side)) = snap_target {
                    self.add_edge(from_node, from_side, to_node, to_side)
                        .is_some()
                } else if (cursor_sx - start_sx).hypot(cursor_sy - start_sy) >= 12.0 {
                    self.add_free_edge(from_node, from_side, cursor_wx, cursor_wy)
                        .is_some()
                } else {
                    false
                }
            }
            CanvasDragMode::ReconnectEdge {
                edge_id,
                end,
                cursor_wx,
                cursor_wy,
                snap_target,
                snapshot_before,
                moved,
                ..
            } => {
                if !moved {
                    return false;
                }
                let free_pt = CanvasPoint::new(self.snap(cursor_wx), self.snap(cursor_wy));
                if let Some(edge) = self.doc.edge_mut(&edge_id) {
                    match (end, snap_target) {
                        (EdgeEndpointKind::To, Some((node_id, side))) => {
                            if edge.from_node.as_deref() != Some(node_id.as_str()) {
                                edge.to_node = Some(node_id);
                                edge.to_side = Some(side);
                                edge.to_point = None;
                            }
                        }
                        (EdgeEndpointKind::To, None) => {
                            edge.to_node = None;
                            edge.to_side = None;
                            edge.to_point = Some(free_pt);
                        }
                        (EdgeEndpointKind::From, Some((node_id, side))) => {
                            if edge.to_node.as_deref() != Some(node_id.as_str()) {
                                edge.from_node = Some(node_id);
                                edge.from_side = Some(side);
                                edge.from_point = None;
                            }
                        }
                        (EdgeEndpointKind::From, None) => {
                            edge.from_node = None;
                            edge.from_side = None;
                            edge.from_point = Some(free_pt);
                        }
                    }
                }
                if self.doc != snapshot_before {
                    self.record_mutation(snapshot_before);
                    true
                } else {
                    false
                }
            }
            CanvasDragMode::Pan { .. } | CanvasDragMode::Marquee { .. } | CanvasDragMode::None => {
                false
            }
        }
    }

    pub fn cancel_drag(&mut self) {
        let drag = std::mem::take(&mut self.drag);
        match drag {
            CanvasDragMode::MoveNodes {
                snapshot_before, ..
            }
            | CanvasDragMode::ResizeNode {
                snapshot_before, ..
            }
            | CanvasDragMode::ReconnectEdge {
                snapshot_before, ..
            } => {
                self.doc = snapshot_before;
            }
            _ => {}
        }
    }

    pub fn is_dragging(&self) -> bool {
        !matches!(self.drag, CanvasDragMode::None)
    }

    /// Returns screen-space bounding rect `(left, top, right, bottom)` of the current selection,
    /// used to anchor the floating Obsidian-style context action bar.
    pub fn selection_screen_bounds(&self, vw: f32, vh: f32) -> Option<(f32, f32, f32, f32)> {
        if !self.selected_nodes.is_empty() {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for node in &self.doc.nodes {
                if self.selected_nodes.contains(&node.id) {
                    let (x1, y1) = self.camera.world_to_screen(node.x, node.y, vw, vh);
                    let (x2, y2) = self.camera.world_to_screen(
                        node.x + node.width,
                        node.y + node.height,
                        vw,
                        vh,
                    );
                    min_x = min_x.min(x1);
                    min_y = min_y.min(y1);
                    max_x = max_x.max(x2);
                    max_y = max_y.max(y2);
                }
            }
            if min_x.is_finite() {
                return Some((min_x, min_y, max_x, max_y));
            }
        }
        if let Some(edge_id) = &self.selected_edge
            && let Some(edge) = self.doc.edge(edge_id)
            && let Some((p0, c1, c2, p3)) = resolve_edge_bezier(&self.doc, edge)
        {
            let mid = eval_cubic_bezier(p0, c1, c2, p3, 0.5);
            let (mx, my) = self.camera.world_to_screen(mid.0, mid.1, vw, vh);
            return Some((mx - 40.0, my - 14.0, mx + 40.0, my + 14.0));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_core::{LineEnding, SourceRevision};

    fn test_session(doc: CanvasDocument) -> CanvasSession {
        let opened = OpenedDocument {
            vault_id: VaultId::new(),
            source_id: SourceId::new(),
            relative_path: "未命名.canvas".to_string(),
            revision: SourceRevision::from_bytes(b"{}"),
            content: "{}".to_string(),
            encoding: TextEncodingInfo {
                has_utf8_bom: false,
                line_ending: LineEnding::Lf,
                trailing_newline: true,
            },
            size_bytes: 2,
            read_mode: DocumentReadMode::Editable,
            degraded_notice: None,
            pending_recovery: None,
        };
        CanvasSession::from_opened(opened, doc)
    }

    #[test]
    fn camera_world_screen_roundtrip_and_zoom_anchor() {
        let mut cam = CanvasCamera {
            center_x: 120.0,
            center_y: -40.0,
            zoom: 1.25,
        };
        let (sx, sy) = cam.world_to_screen(220.0, 60.0, 1000.0, 700.0);
        let (wx, wy) = cam.screen_to_world(sx, sy, 1000.0, 700.0);
        assert!((wx - 220.0).abs() < 1e-3);
        assert!((wy - 60.0).abs() < 1e-3);

        // Zooming at (sx, sy) keeps the world point under cursor invariant.
        cam.zoom_at_screen_point(1.5, sx, sy, 1000.0, 700.0);
        let (wx2, wy2) = cam.screen_to_world(sx, sy, 1000.0, 700.0);
        assert!((wx2 - 220.0).abs() < 1e-2);
        assert!((wy2 - 60.0).abs() < 1e-2);
    }

    #[test]
    fn group_drag_moves_contained_cards_and_undo_restores() {
        let mut s = test_session(CanvasDocument::empty());
        let gid = s.add_group(0.0, 0.0);
        let cid = s.add_text_card(0.0, 0.0);
        let orig_card_x = s.doc.node(&cid).unwrap().x;

        // Click on group header/body (inside group but outside the card).
        let group = s.doc.node(&gid).unwrap().clone();
        let (gsx, gsy) = s
            .camera
            .world_to_screen(group.x + 12.0, group.y + 12.0, 1200.0, 800.0);
        s.on_left_mouse_down(gsx, gsy, 1200.0, 800.0, false, false);
        s.on_mouse_move(gsx + 100.0, gsy + 60.0, 1200.0, 800.0);
        assert!(s.on_mouse_up());

        let moved_card_x = s.doc.node(&cid).unwrap().x;
        assert!((moved_card_x - (orig_card_x + 100.0)).abs() <= DEFAULT_GRID_STEP);

        assert!(s.undo());
        assert_eq!(s.doc.node(&cid).unwrap().x, orig_card_x);
        assert!(s.redo());
        assert_eq!(s.doc.node(&cid).unwrap().x, moved_card_x);
    }

    #[test]
    fn duplicate_and_delete_nodes_cleans_up_edges() {
        let mut s = test_session(CanvasDocument::empty());
        let a = s.add_text_card(-200.0, 0.0);
        let b = s.add_text_card(200.0, 0.0);
        assert!(
            s.add_edge(a.clone(), EdgeSide::Right, b.clone(), EdgeSide::Left)
                .is_some()
        );
        assert_eq!(s.doc.edges.len(), 1);

        s.select_all();
        assert!(s.duplicate_selection());
        assert_eq!(s.doc.nodes.len(), 4);
        assert_eq!(s.doc.edges.len(), 2);

        // Delete duplicated selection -> returns to 2 nodes and 1 edge.
        assert!(s.delete_selection());
        assert_eq!(s.doc.nodes.len(), 2);
        assert_eq!(s.doc.edges.len(), 1);
    }

    #[test]
    fn resize_handle_clamps_to_minimum_dimensions() {
        let mut s = test_session(CanvasDocument::empty());
        let id = s.add_text_card(0.0, 0.0);
        let node = s.doc.node(&id).unwrap().clone();
        let (se_wx, se_wy) = ResizeHandle::SouthEast.world_pos(&node);
        let (sx, sy) = s.camera.world_to_screen(se_wx, se_wy, 1200.0, 800.0);
        assert_eq!(
            s.hit_test(sx, sy, 1200.0, 800.0),
            CanvasHit::ResizeHandle(id.clone(), ResizeHandle::SouthEast)
        );
        s.on_left_mouse_down(sx, sy, 1200.0, 800.0, false, false);
        s.on_mouse_move(sx - 500.0, sy - 500.0, 1200.0, 800.0);
        assert!(s.on_mouse_up());
        let resized = s.doc.node(&id).unwrap();
        assert!(resized.width >= 120.0);
        assert!(resized.height >= 56.0);
    }

    #[test]
    fn edge_cycle_arrows_covers_all_four_combinations() {
        let mut s = test_session(CanvasDocument::empty());
        let a = s.add_text_card(-150.0, 0.0);
        let b = s.add_text_card(150.0, 0.0);
        let eid = s
            .add_edge(a, EdgeSide::Right, b, EdgeSide::Left)
            .expect("edge");
        let get = |sess: &CanvasSession| {
            let e = sess.doc.edge(&eid).unwrap();
            (e.effective_from_end(), e.effective_to_end())
        };
        assert_eq!(get(&s), (EdgeEnd::None, EdgeEnd::Arrow));
        s.cycle_selected_edge_arrows();
        assert_eq!(get(&s), (EdgeEnd::Arrow, EdgeEnd::Arrow));
        s.cycle_selected_edge_arrows();
        assert_eq!(get(&s), (EdgeEnd::None, EdgeEnd::None));
        s.cycle_selected_edge_arrows();
        assert_eq!(get(&s), (EdgeEnd::Arrow, EdgeEnd::None));
        s.cycle_selected_edge_arrows();
        assert_eq!(get(&s), (EdgeEnd::None, EdgeEnd::Arrow));
    }

    #[test]
    fn port_drag_creates_dangling_edge_and_can_reconnect_to_card_with_snap() {
        let mut s = test_session(CanvasDocument::empty());
        let a = s.add_text_card(-200.0, 0.0);
        let b = s.add_text_card(240.0, 0.0);
        s.select_single_node(a.clone());

        let node_a = s.doc.node(&a).unwrap().clone();
        let (awx, awy) = node_a.anchor_point(EdgeSide::Bottom);
        let (asx, asy) = s.camera.world_to_screen(awx, awy, 1200.0, 800.0);
        // Bottom port dot sits 10px outward (+Y).
        let (port_sx, port_sy) = (asx, asy + 10.0);
        assert_eq!(
            s.hit_test(port_sx, port_sy, 1200.0, 800.0),
            CanvasHit::Port(a.clone(), EdgeSide::Bottom)
        );

        // 1. Clicking port without dragging past threshold should NOT create a stub edge.
        s.on_left_mouse_down(port_sx, port_sy, 1200.0, 800.0, false, false);
        s.on_mouse_move(port_sx + 4.0, port_sy + 4.0, 1200.0, 800.0);
        assert!(!s.on_mouse_up());
        assert!(s.doc.edges.is_empty());

        // 2. Dragging port to empty space creates a dangling edge.
        s.on_left_mouse_down(port_sx, port_sy, 1200.0, 800.0, false, false);
        s.on_mouse_move(port_sx + 120.0, port_sy + 140.0, 1200.0, 800.0);
        assert!(s.on_mouse_up());
        assert_eq!(s.doc.edges.len(), 1);
        let eid = s.doc.edges[0].id.clone();
        assert_eq!(s.selected_edge.as_deref(), Some(eid.as_str()));
        assert_eq!(s.doc.edges[0].from_node.as_deref(), Some(a.as_str()));
        assert_eq!(s.doc.edges[0].to_node, None);
        assert!(s.doc.edges[0].to_point.is_some());
        assert!(s.selection_screen_bounds(1200.0, 800.0).is_some());

        // 3. Dragging the dangling To endpoint onto card B snaps and attaches it to card B.
        let ep = s.doc.resolve_edge_endpoints(&s.doc.edges[0]).unwrap();
        let (tip_sx, tip_sy) = s
            .camera
            .world_to_screen(ep.to_pos.0, ep.to_pos.1, 1200.0, 800.0);
        assert_eq!(
            s.hit_test(tip_sx, tip_sy, 1200.0, 800.0),
            CanvasHit::EdgeEndpoint(eid.clone(), EdgeEndpointKind::To)
        );
        let node_b = s.doc.node(&b).unwrap().clone();
        let (bwx, bwy) = node_b.anchor_point(EdgeSide::Left);
        let (bsx, bsy) = s.camera.world_to_screen(bwx, bwy, 1200.0, 800.0);
        s.on_left_mouse_down(tip_sx, tip_sy, 1200.0, 800.0, false, false);
        s.on_mouse_move(bsx - 6.0, bsy, 1200.0, 800.0);
        assert!(s.on_mouse_up());
        let edge = s.doc.edge(&eid).unwrap();
        assert_eq!(edge.to_node.as_deref(), Some(b.as_str()));
        assert_eq!(edge.to_side, Some(EdgeSide::Left));
        assert_eq!(edge.to_point, None);

        // 4. Clicking an attached endpoint without dragging must NOT detach it.
        let ep2 = s.doc.resolve_edge_endpoints(edge).unwrap();
        let (att_sx, att_sy) = s
            .camera
            .world_to_screen(ep2.to_pos.0, ep2.to_pos.1, 1200.0, 800.0);
        s.on_left_mouse_down(att_sx, att_sy, 1200.0, 800.0, false, false);
        assert!(!s.on_mouse_up());
        assert_eq!(
            s.doc.edge(&eid).unwrap().to_node.as_deref(),
            Some(b.as_str())
        );

        // 5. Dragging an attached endpoint back to empty space detaches it into a dangling edge.
        s.on_left_mouse_down(att_sx, att_sy, 1200.0, 800.0, false, false);
        s.on_mouse_move(att_sx, att_sy + 180.0, 1200.0, 800.0);
        assert!(s.on_mouse_up());
        let detached = s.doc.edge(&eid).unwrap();
        assert_eq!(detached.to_node, None);
        assert!(detached.to_point.is_some());

        // 6. Deleting source card A cleans up the dangling edge; undo restores both.
        s.select_single_node(a);
        assert!(s.delete_selection());
        assert!(s.doc.edges.is_empty());
        assert!(s.undo());
        assert_eq!(s.doc.edges.len(), 1);
    }

    #[test]
    fn port_drag_still_snaps_directly_to_target_card() {
        let mut s = test_session(CanvasDocument::empty());
        let a = s.add_text_card(-200.0, 0.0);
        let b = s.add_text_card(200.0, 0.0);
        s.select_single_node(a.clone());

        let node_a = s.doc.node(&a).unwrap().clone();
        let (awx, awy) = node_a.anchor_point(EdgeSide::Right);
        let (asx, asy) = s.camera.world_to_screen(awx, awy, 1200.0, 800.0);
        let (port_sx, port_sy) = (asx + 10.0, asy);

        let node_b = s.doc.node(&b).unwrap().clone();
        let (bwx, bwy) = node_b.anchor_point(EdgeSide::Left);
        let (bsx, bsy) = s.camera.world_to_screen(bwx, bwy, 1200.0, 800.0);

        s.on_left_mouse_down(port_sx, port_sy, 1200.0, 800.0, false, false);
        s.on_mouse_move(bsx - 8.0, bsy + 4.0, 1200.0, 800.0);
        assert!(s.on_mouse_up());

        assert_eq!(s.doc.edges.len(), 1);
        let edge = &s.doc.edges[0];
        assert_eq!(edge.from_node.as_deref(), Some(a.as_str()));
        assert_eq!(edge.from_side, Some(EdgeSide::Right));
        assert_eq!(edge.to_node.as_deref(), Some(b.as_str()));
        assert_eq!(edge.to_side, Some(EdgeSide::Left));
        assert_eq!(edge.to_point, None);
    }
}
