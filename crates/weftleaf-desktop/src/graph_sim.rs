//! Pure-Rust force-directed graph layout, Barnes-Hut repulsion, camera projection,
//! and click-vs-drag pointer interaction state machine for Weftleaf's Relationship Graph.

use std::collections::HashMap;
use std::f32::consts::TAU;

use weftleaf_core::{GraphNodeKind, IndexGeneration, SourceId, VaultGraph, VaultId};

const GOLDEN_ANGLE: f32 = 2.399_963_2; // pi * (3 - sqrt(5))
const REPULSION_STRENGTH: f32 = 10500.0;
const SOFTENING_SQ: f32 = 400.0;
const LINK_REST_LENGTH: f32 = 115.0;
const LINK_STRENGTH: f32 = 0.055;
const CENTER_GRAVITY: f32 = 0.008;
const MIN_NODE_SPACING: f32 = 72.0;
const COLLISION_STRENGTH: f32 = 0.42;
const DAMPING: f32 = 0.84;
const MAX_SPEED: f32 = 28.0;
const ALPHA_DECAY: f32 = 0.988;
const ALPHA_MIN: f32 = 0.004;
const BARNES_HUT_THRESHOLD: usize = 250;
const BARNES_HUT_THETA: f32 = 0.7;
const BARNES_HUT_MAX_DEPTH: usize = 20;
const INITIAL_WARMUP_STEPS: usize = 220;

pub const MIN_ZOOM: f32 = 0.15;
pub const MAX_ZOOM: f32 = 4.0;
pub const DRAG_THRESHOLD_PX: f32 = 5.0;

#[derive(Debug, Clone)]
pub struct SimNode {
    pub id: String,
    pub kind: GraphNodeKind,
    pub label: String,
    pub title: Option<String>,
    pub source_id: Option<SourceId>,
    pub relative_path: Option<String>,
    pub degree: u32,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub radius: f32,
}

impl SimNode {
    pub fn world_radius(kind: GraphNodeKind, degree: u32) -> f32 {
        let d = (degree as f32).sqrt();
        match kind {
            GraphNodeKind::Note => (4.2 + d * 1.5).clamp(4.2, 9.8),
            GraphNodeKind::Unresolved => (3.8 + d * 0.85).clamp(3.8, 6.2),
        }
    }

    pub fn screen_radius(&self, zoom: f32) -> f32 {
        (self.radius * zoom).clamp(3.0, 20.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimEdge {
    pub a: usize,
    pub b: usize,
    pub weight: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct GraphCamera {
    pub center_x: f32,
    pub center_y: f32,
    pub zoom: f32,
}

impl Default for GraphCamera {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_y: 0.0,
            zoom: 1.0,
        }
    }
}

impl GraphCamera {
    pub fn world_to_screen(
        &self,
        wx: f32,
        wy: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> (f32, f32) {
        let sx = (wx - self.center_x) * self.zoom + viewport_w * 0.5;
        let sy = (wy - self.center_y) * self.zoom + viewport_h * 0.5;
        (sx, sy)
    }

    pub fn screen_to_world(
        &self,
        sx: f32,
        sy: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> (f32, f32) {
        let inv_zoom = if self.zoom > 1e-6 {
            1.0 / self.zoom
        } else {
            1.0
        };
        let wx = (sx - viewport_w * 0.5) * inv_zoom + self.center_x;
        let wy = (sy - viewport_h * 0.5) * inv_zoom + self.center_y;
        (wx, wy)
    }

    pub fn pan_by_screen_delta(&mut self, dx: f32, dy: f32) {
        let inv_zoom = if self.zoom > 1e-6 {
            1.0 / self.zoom
        } else {
            1.0
        };
        self.center_x -= dx * inv_zoom;
        self.center_y -= dy * inv_zoom;
    }

    pub fn zoom_at_screen_point(
        &mut self,
        factor: f32,
        sx: f32,
        sy: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let (wx_before, wy_before) = self.screen_to_world(sx, sy, viewport_w, viewport_h);
        let next_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (next_zoom - self.zoom).abs() < 1e-6 {
            return;
        }
        self.zoom = next_zoom;
        let (wx_after, wy_after) = self.screen_to_world(sx, sy, viewport_w, viewport_h);
        self.center_x += wx_before - wx_after;
        self.center_y += wy_before - wy_after;
    }

    pub fn fit_nodes(&mut self, nodes: &[SimNode], viewport_w: f32, viewport_h: f32) {
        if nodes.is_empty() || viewport_w <= 16.0 || viewport_h <= 16.0 {
            *self = Self::default();
            return;
        }

        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for node in nodes {
            min_x = min_x.min(node.x - node.radius);
            max_x = max_x.max(node.x + node.radius);
            min_y = min_y.min(node.y - node.radius);
            max_y = max_y.max(node.y + node.radius);
        }

        self.center_x = (min_x + max_x) * 0.5;
        self.center_y = (min_y + max_y) * 0.5;

        let span_x = (max_x - min_x).max(160.0);
        let span_y = (max_y - min_y).max(140.0);
        // Leave generous padding for node labels around the outer edge.
        let pad_x = (viewport_w * 0.14).clamp(72.0, 150.0);
        let pad_y = (viewport_h * 0.14).clamp(64.0, 130.0);
        let avail_w = (viewport_w - pad_x * 2.0).max(80.0);
        let avail_h = (viewport_h - pad_y * 2.0).max(80.0);

        let fit_zoom = (avail_w / span_x).min(avail_h / span_y);
        self.zoom = fit_zoom.clamp(MIN_ZOOM, 1.05);
    }
}

#[derive(Debug, Default)]
pub struct GraphSimulation {
    pub vault_id: Option<VaultId>,
    pub index_generation: Option<IndexGeneration>,
    pub total_notes: u64,
    pub truncated: bool,
    pub nodes: Vec<SimNode>,
    pub edges: Vec<SimEdge>,
    adjacency: Vec<Vec<usize>>,
    pub camera: GraphCamera,
    pub alpha: f32,
    pub pinned_node: Option<usize>,
    pub needs_initial_fit: bool,
}

impl GraphSimulation {
    pub fn clear(&mut self) {
        self.vault_id = None;
        self.index_generation = None;
        self.total_notes = 0;
        self.truncated = false;
        self.nodes.clear();
        self.edges.clear();
        self.adjacency.clear();
        self.camera = GraphCamera::default();
        self.alpha = 0.0;
        self.pinned_node = None;
        self.needs_initial_fit = false;
    }

    /// Loads a fresh `VaultGraph` snapshot, preserving coordinates for nodes that already
    /// existed in the same vault and running a fast warmup layout when the graph is new.
    pub fn load_graph(&mut self, graph: VaultGraph, preserve_positions: bool) {
        let same_vault = preserve_positions && self.vault_id == Some(graph.vault_id);
        let prev_positions: HashMap<String, (f32, f32)> = if same_vault {
            self.nodes
                .iter()
                .map(|n| (n.id.clone(), (n.x, n.y)))
                .collect()
        } else {
            HashMap::new()
        };

        self.vault_id = Some(graph.vault_id);
        self.index_generation = Some(graph.index_generation);
        self.total_notes = graph.total_notes;
        self.truncated = graph.truncated;
        self.pinned_node = None;

        let n = graph.nodes.len();
        let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(n);
        let mut nodes = Vec::with_capacity(n);
        let mut new_indices = Vec::new();

        // Place higher-degree hubs closer to the center on a deterministic golden-angle spiral.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&i, &j| {
            graph.nodes[j]
                .degree
                .cmp(&graph.nodes[i].degree)
                .then_with(|| graph.nodes[i].id.cmp(&graph.nodes[j].id))
        });
        let mut rank_of = vec![0usize; n];
        for (rank, &idx) in order.iter().enumerate() {
            rank_of[idx] = rank;
        }

        let mut preserved_count = 0usize;
        for (idx, raw) in graph.nodes.into_iter().enumerate() {
            let radius = SimNode::world_radius(raw.kind, raw.degree);
            let (x, y) = if let Some(&(px, py)) = prev_positions.get(&raw.id) {
                preserved_count += 1;
                (px, py)
            } else {
                new_indices.push(idx);
                let rank = rank_of[idx] as f32;
                let jitter = stable_unit_hash(&raw.id);
                let dist = 34.0 * (rank + 0.6).sqrt();
                let angle = rank * GOLDEN_ANGLE + jitter * 0.25 * TAU;
                (dist * angle.cos(), dist * angle.sin())
            };
            id_to_idx.insert(raw.id.clone(), idx);
            nodes.push(SimNode {
                id: raw.id,
                kind: raw.kind,
                label: raw.label,
                title: raw.title,
                source_id: raw.source_id,
                relative_path: raw.relative_path,
                degree: raw.degree,
                x,
                y,
                vx: 0.0,
                vy: 0.0,
                radius,
            });
        }

        let mut edges = Vec::with_capacity(graph.edges.len());
        let mut adjacency = vec![Vec::new(); n];
        for edge in graph.edges {
            if let (Some(&a), Some(&b)) = (id_to_idx.get(&edge.source), id_to_idx.get(&edge.target))
                && a != b
            {
                edges.push(SimEdge {
                    a,
                    b,
                    weight: edge.weight,
                });
                adjacency[a].push(b);
                adjacency[b].push(a);
            }
        }

        // If refreshing an existing layout, place newly added nodes near the centroid of their
        // already-positioned neighbors so incremental edits feel calm and spatial.
        if preserved_count > 0 && !new_indices.is_empty() {
            for &idx in &new_indices {
                let mut sum_x = 0.0_f32;
                let mut sum_y = 0.0_f32;
                let mut count = 0usize;
                for &nbr in &adjacency[idx] {
                    if prev_positions.contains_key(&nodes[nbr].id) {
                        sum_x += nodes[nbr].x;
                        sum_y += nodes[nbr].y;
                        count += 1;
                    }
                }
                if count > 0 {
                    let angle = stable_unit_hash(&nodes[idx].id) * TAU;
                    nodes[idx].x = sum_x / count as f32 + 48.0 * angle.cos();
                    nodes[idx].y = sum_y / count as f32 + 48.0 * angle.sin();
                }
            }
        }

        self.nodes = nodes;
        self.edges = edges;
        self.adjacency = adjacency;

        if n == 0 {
            self.alpha = 0.0;
            self.needs_initial_fit = false;
            return;
        }

        if preserved_count == 0 {
            self.alpha = 1.0;
            // Warm up synchronously so the first painted frame is already neatly untangled.
            let warmup_steps = if n > 600 { 45 } else { INITIAL_WARMUP_STEPS };
            for _ in 0..warmup_steps {
                self.step_internal(true);
            }
            // Leave gentle residual energy so the graph finishes settling smoothly after opening.
            self.alpha = 0.24;
            self.needs_initial_fit = true;
        } else if !new_indices.is_empty() {
            self.alpha = self.alpha.max(0.28);
        } else {
            self.alpha = self.alpha.max(0.08);
        }
    }

    pub fn relayout(&mut self, viewport_w: f32, viewport_h: f32) {
        let n = self.nodes.len();
        if n == 0 {
            return;
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&i, &j| {
            self.nodes[j]
                .degree
                .cmp(&self.nodes[i].degree)
                .then_with(|| self.nodes[i].id.cmp(&self.nodes[j].id))
        });
        for (rank, &idx) in order.iter().enumerate() {
            let r = rank as f32;
            let jitter = stable_unit_hash(&self.nodes[idx].id);
            let dist = 34.0 * (r + 0.6).sqrt();
            let angle = r * GOLDEN_ANGLE + jitter * 0.25 * TAU;
            self.nodes[idx].x = dist * angle.cos();
            self.nodes[idx].y = dist * angle.sin();
            self.nodes[idx].vx = 0.0;
            self.nodes[idx].vy = 0.0;
        }
        self.pinned_node = None;
        self.alpha = 1.0;
        let warmup_steps = if n > 600 { 45 } else { INITIAL_WARMUP_STEPS };
        for _ in 0..warmup_steps {
            self.step_internal(true);
        }
        self.alpha = 0.26;
        if viewport_w > 16.0 && viewport_h > 16.0 {
            self.camera.fit_nodes(&self.nodes, viewport_w, viewport_h);
            self.needs_initial_fit = false;
        } else {
            self.needs_initial_fit = true;
        }
    }

    pub fn is_active(&self) -> bool {
        !self.nodes.is_empty() && (self.alpha >= ALPHA_MIN || self.pinned_node.is_some())
    }

    pub fn reheat(&mut self, min_alpha: f32) {
        self.alpha = self.alpha.max(min_alpha.clamp(ALPHA_MIN, 1.0));
    }

    pub fn pin_node(&mut self, idx: usize, wx: f32, wy: f32) {
        if let Some(node) = self.nodes.get_mut(idx) {
            self.pinned_node = Some(idx);
            node.x = wx;
            node.y = wy;
            node.vx = 0.0;
            node.vy = 0.0;
            self.reheat(0.35);
        }
    }

    pub fn unpin_node(&mut self) {
        if self.pinned_node.take().is_some() {
            self.reheat(0.24);
        }
    }

    pub fn is_neighbor(&self, a: usize, b: usize) -> bool {
        self.adjacency.get(a).is_some_and(|nbrs| nbrs.contains(&b))
    }

    pub fn step(&mut self) -> bool {
        if !self.is_active() {
            return false;
        }
        self.step_internal(false);
        self.is_active()
    }

    fn step_internal(&mut self, is_warmup: bool) {
        let n = self.nodes.len();
        if n == 0 {
            self.alpha = 0.0;
            return;
        }

        let mut fx = vec![0.0_f32; n];
        let mut fy = vec![0.0_f32; n];

        // 1. Repulsive forces (exact pairwise for small/medium vaults, Barnes-Hut for large vaults).
        if n <= BARNES_HUT_THRESHOLD {
            for i in 0..n {
                let xi = self.nodes[i].x;
                let yi = self.nodes[i].y;
                for j in (i + 1)..n {
                    let mut dx = xi - self.nodes[j].x;
                    let mut dy = yi - self.nodes[j].y;
                    let mut dist_sq = dx * dx + dy * dy;
                    if dist_sq < 1e-4 {
                        dx = 0.1 * ((i as f32 * 1.7 + j as f32).cos());
                        dy = 0.1 * ((i as f32 * 1.7 + j as f32).sin());
                        dist_sq = dx * dx + dy * dy + 1e-4;
                    }
                    let dist = dist_sq.sqrt();
                    let inv_dist = 1.0 / dist;
                    let mut force = REPULSION_STRENGTH / (dist_sq + SOFTENING_SQ);
                    let min_sep = MIN_NODE_SPACING + self.nodes[i].radius + self.nodes[j].radius;
                    if dist < min_sep {
                        force += (min_sep - dist) * COLLISION_STRENGTH;
                    }
                    let push_x = dx * inv_dist * force;
                    let push_y = dy * inv_dist * force;
                    fx[i] += push_x;
                    fy[i] += push_y;
                    fx[j] -= push_x;
                    fy[j] -= push_y;
                }
            }
        } else {
            let tree = QuadTree::build(&self.nodes);
            for i in 0..n {
                let (rx, ry) = tree.compute_repulsion(
                    i,
                    self.nodes[i].x,
                    self.nodes[i].y,
                    self.nodes[i].radius,
                    &self.nodes,
                );
                fx[i] += rx;
                fy[i] += ry;
            }
        }

        // 2. Spring attraction along edges.
        for edge in &self.edges {
            let a = edge.a;
            let b = edge.b;
            let dx = self.nodes[b].x - self.nodes[a].x;
            let dy = self.nodes[b].y - self.nodes[a].y;
            let dist = (dx * dx + dy * dy).sqrt().max(1e-3);
            let deg_min = self.nodes[a].degree.min(self.nodes[b].degree).max(1) as f32;
            let hub_pad = ((self.nodes[a].degree + self.nodes[b].degree) as f32).sqrt() * 8.0;
            let rest_len = LINK_REST_LENGTH + hub_pad;
            let strength = LINK_STRENGTH / deg_min.sqrt();
            let displacement = dist - rest_len;
            let pull = displacement * strength;
            let ux = dx / dist;
            let uy = dy / dist;
            fx[a] += ux * pull;
            fy[a] += uy * pull;
            fx[b] -= ux * pull;
            fy[b] -= uy * pull;
        }

        // 3. Gentle center gravity (slightly stronger for isolated nodes so they stay nicely framed).
        for i in 0..n {
            let gravity = if self.nodes[i].degree == 0 {
                CENTER_GRAVITY * 1.4
            } else {
                CENTER_GRAVITY
            };
            fx[i] -= self.nodes[i].x * gravity;
            fy[i] -= self.nodes[i].y * gravity;
        }

        // 4. Integrate velocities and positions with cooling alpha.
        let step_scale = if is_warmup {
            0.55 + 0.45 * self.alpha
        } else {
            (0.25 + 0.75 * self.alpha).clamp(0.15, 1.0)
        };

        let mut max_motion_sq = 0.0_f32;
        for i in 0..n {
            if self.pinned_node == Some(i) {
                self.nodes[i].vx = 0.0;
                self.nodes[i].vy = 0.0;
                continue;
            }
            let node = &mut self.nodes[i];
            node.vx = (node.vx + fx[i] * step_scale) * DAMPING;
            node.vy = (node.vy + fy[i] * step_scale) * DAMPING;
            let speed_sq = node.vx * node.vx + node.vy * node.vy;
            if speed_sq > MAX_SPEED * MAX_SPEED {
                let scale = MAX_SPEED / speed_sq.sqrt();
                node.vx *= scale;
                node.vy *= scale;
            }
            node.x += node.vx;
            node.y += node.vy;
            max_motion_sq = max_motion_sq.max(node.vx * node.vx + node.vy * node.vy);
        }

        if self.pinned_node.is_some() {
            self.alpha = (self.alpha * 0.996).max(0.22);
        } else {
            self.alpha *= ALPHA_DECAY;
            if !is_warmup && self.alpha < 0.05 && max_motion_sq < 0.0025 {
                self.alpha = 0.0;
            }
            if self.alpha < ALPHA_MIN {
                self.alpha = 0.0;
            }
        }
    }

    pub fn hit_test(&self, sx: f32, sy: f32, viewport_w: f32, viewport_h: f32) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (idx, node) in self.nodes.iter().enumerate() {
            let (nx, ny) = self
                .camera
                .world_to_screen(node.x, node.y, viewport_w, viewport_h);
            let hit_r = (node.screen_radius(self.camera.zoom) + 6.0).max(12.0);
            let dx = sx - nx;
            let dy = sy - ny;
            let dist_sq = dx * dx + dy * dy;
            if dist_sq <= hit_r * hit_r {
                let replace = match best {
                    None => true,
                    Some((_, best_d2)) => dist_sq < best_d2,
                };
                if replace {
                    best = Some((idx, dist_sq));
                }
            }
        }
        best.map(|(idx, _)| idx)
    }

    pub fn fit_if_needed(&mut self, viewport_w: f32, viewport_h: f32) {
        if self.needs_initial_fit && viewport_w > 16.0 && viewport_h > 16.0 {
            self.camera.fit_nodes(&self.nodes, viewport_w, viewport_h);
            self.needs_initial_fit = false;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PointerGesture {
    PressedNode {
        node_idx: usize,
        down_x: f32,
        down_y: f32,
        grab_offset_wx: f32,
        grab_offset_wy: f32,
        dragged: bool,
    },
    PanningCanvas {
        last_x: f32,
        last_y: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerAction {
    None,
    Changed,
    OpenNode(usize),
}

#[derive(Debug, Default)]
pub struct GraphInteraction {
    pub hovered_node: Option<usize>,
    gesture: Option<PointerGesture>,
}

impl GraphInteraction {
    pub fn reset(&mut self) {
        self.hovered_node = None;
        self.gesture = None;
    }

    pub fn active_focus_node(&self) -> Option<usize> {
        match self.gesture {
            Some(PointerGesture::PressedNode { node_idx, .. }) => Some(node_idx),
            _ => self.hovered_node,
        }
    }

    pub fn is_dragging_node(&self) -> bool {
        matches!(
            self.gesture,
            Some(PointerGesture::PressedNode { dragged: true, .. })
        )
    }

    pub fn is_panning(&self) -> bool {
        matches!(self.gesture, Some(PointerGesture::PanningCanvas { .. }))
    }

    pub fn on_mouse_down(
        &mut self,
        sim: &mut GraphSimulation,
        sx: f32,
        sy: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> bool {
        if let Some(node_idx) = sim.hit_test(sx, sy, viewport_w, viewport_h) {
            let (wx, wy) = sim.camera.screen_to_world(sx, sy, viewport_w, viewport_h);
            let node = &sim.nodes[node_idx];
            self.hovered_node = Some(node_idx);
            self.gesture = Some(PointerGesture::PressedNode {
                node_idx,
                down_x: sx,
                down_y: sy,
                grab_offset_wx: node.x - wx,
                grab_offset_wy: node.y - wy,
                dragged: false,
            });
            true
        } else {
            self.gesture = Some(PointerGesture::PanningCanvas {
                last_x: sx,
                last_y: sy,
            });
            true
        }
    }

    pub fn on_mouse_move(
        &mut self,
        sim: &mut GraphSimulation,
        sx: f32,
        sy: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> bool {
        match &mut self.gesture {
            Some(PointerGesture::PressedNode {
                node_idx,
                down_x,
                down_y,
                grab_offset_wx,
                grab_offset_wy,
                dragged,
            }) => {
                let dx = sx - *down_x;
                let dy = sy - *down_y;
                if !*dragged && (dx * dx + dy * dy) > DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
                    *dragged = true;
                }
                if *dragged {
                    let (wx, wy) = sim.camera.screen_to_world(sx, sy, viewport_w, viewport_h);
                    sim.pin_node(*node_idx, wx + *grab_offset_wx, wy + *grab_offset_wy);
                    self.hovered_node = Some(*node_idx);
                    return true;
                }
                false
            }
            Some(PointerGesture::PanningCanvas { last_x, last_y }) => {
                let dx = sx - *last_x;
                let dy = sy - *last_y;
                *last_x = sx;
                *last_y = sy;
                sim.camera.pan_by_screen_delta(dx, dy);
                true
            }
            None => {
                let next_hover = sim.hit_test(sx, sy, viewport_w, viewport_h);
                if next_hover != self.hovered_node {
                    self.hovered_node = next_hover;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn on_mouse_up(
        &mut self,
        sim: &mut GraphSimulation,
        sx: f32,
        sy: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> PointerAction {
        let Some(gesture) = self.gesture.take() else {
            return PointerAction::None;
        };
        match gesture {
            PointerGesture::PressedNode {
                node_idx, dragged, ..
            } => {
                sim.unpin_node();
                self.hovered_node = sim.hit_test(sx, sy, viewport_w, viewport_h);
                if !dragged && node_idx < sim.nodes.len() {
                    PointerAction::OpenNode(node_idx)
                } else {
                    PointerAction::Changed
                }
            }
            PointerGesture::PanningCanvas { .. } => {
                self.hovered_node = sim.hit_test(sx, sy, viewport_w, viewport_h);
                PointerAction::Changed
            }
        }
    }

    pub fn on_mouse_cancel(&mut self, sim: &mut GraphSimulation) -> bool {
        let had_gesture = self.gesture.take().is_some();
        let had_pin = sim.pinned_node.is_some();
        sim.unpin_node();
        had_gesture || had_pin
    }
}

fn stable_unit_hash(s: &str) -> f32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ((h >> 40) as f32) / ((1u32 << 24) as f32)
}

// --- 2D Barnes-Hut Quadtree for O(N log N) repulsion on large vaults ---

struct QuadNode {
    cx: f32,
    cy: f32,
    half_size: f32,
    mass: f32,
    com_x: f32,
    com_y: f32,
    body: Option<usize>,
    children: [Option<usize>; 4],
}

impl QuadNode {
    fn new(cx: f32, cy: f32, half_size: f32) -> Self {
        Self {
            cx,
            cy,
            half_size,
            mass: 0.0,
            com_x: 0.0,
            com_y: 0.0,
            body: None,
            children: [None; 4],
        }
    }

    fn is_leaf(&self) -> bool {
        self.children.iter().all(Option::is_none)
    }

    fn quadrant_for(&self, x: f32, y: f32) -> usize {
        let east = usize::from(x >= self.cx);
        let south = usize::from(y >= self.cy);
        (south << 1) | east
    }

    fn child_center(&self, q: usize) -> (f32, f32, f32) {
        let quarter = self.half_size * 0.5;
        let dx = if (q & 1) != 0 { quarter } else { -quarter };
        let dy = if (q & 2) != 0 { quarter } else { -quarter };
        (self.cx + dx, self.cy + dy, quarter)
    }
}

struct QuadTree {
    arena: Vec<QuadNode>,
}

impl QuadTree {
    fn build(nodes: &[SimNode]) -> Self {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for n in nodes {
            min_x = min_x.min(n.x);
            max_x = max_x.max(n.x);
            min_y = min_y.min(n.y);
            max_y = max_y.max(n.y);
        }
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        let half_size = ((max_x - min_x).max(max_y - min_y) * 0.5 + 16.0).max(64.0);

        let mut tree = Self {
            arena: Vec::with_capacity(nodes.len() * 2),
        };
        tree.arena.push(QuadNode::new(cx, cy, half_size));

        for (idx, n) in nodes.iter().enumerate() {
            tree.insert(0, idx, n.x, n.y, nodes, 0);
        }
        tree
    }

    fn insert(
        &mut self,
        node_idx: usize,
        body_idx: usize,
        bx: f32,
        by: f32,
        nodes: &[SimNode],
        depth: usize,
    ) {
        let new_mass = self.arena[node_idx].mass + 1.0;
        self.arena[node_idx].com_x =
            (self.arena[node_idx].com_x * self.arena[node_idx].mass + bx) / new_mass;
        self.arena[node_idx].com_y =
            (self.arena[node_idx].com_y * self.arena[node_idx].mass + by) / new_mass;
        self.arena[node_idx].mass = new_mass;

        if depth >= BARNES_HUT_MAX_DEPTH {
            return;
        }

        if self.arena[node_idx].is_leaf() {
            match self.arena[node_idx].body {
                None => {
                    self.arena[node_idx].body = Some(body_idx);
                    return;
                }
                Some(existing_body) => {
                    self.arena[node_idx].body = None;
                    let ex = nodes[existing_body].x;
                    let ey = nodes[existing_body].y;
                    let eq = self.arena[node_idx].quadrant_for(ex, ey);
                    let child = self.ensure_child(node_idx, eq);
                    self.insert(child, existing_body, ex, ey, nodes, depth + 1);
                }
            }
        }

        let q = self.arena[node_idx].quadrant_for(bx, by);
        let child = self.ensure_child(node_idx, q);
        self.insert(child, body_idx, bx, by, nodes, depth + 1);
    }

    fn ensure_child(&mut self, parent_idx: usize, q: usize) -> usize {
        if let Some(child) = self.arena[parent_idx].children[q] {
            return child;
        }
        let (cx, cy, half) = self.arena[parent_idx].child_center(q);
        let child_idx = self.arena.len();
        self.arena.push(QuadNode::new(cx, cy, half));
        self.arena[parent_idx].children[q] = Some(child_idx);
        child_idx
    }

    fn compute_repulsion(
        &self,
        body_idx: usize,
        bx: f32,
        by: f32,
        br: f32,
        nodes: &[SimNode],
    ) -> (f32, f32) {
        let mut fx = 0.0_f32;
        let mut fy = 0.0_f32;
        let mut stack = Vec::with_capacity(32);
        stack.push(0usize);

        while let Some(idx) = stack.pop() {
            let cell = &self.arena[idx];
            if cell.mass <= 0.0 {
                continue;
            }
            if cell.is_leaf() && cell.body == Some(body_idx) && cell.mass <= 1.0 {
                continue;
            }

            let dx = bx - cell.com_x;
            let dy = by - cell.com_y;
            let dist_sq = dx * dx + dy * dy;
            let dist = dist_sq.sqrt().max(1e-3);
            let width = cell.half_size * 2.0;

            if cell.is_leaf() || (width / dist) < BARNES_HUT_THETA {
                let mut force = (REPULSION_STRENGTH * cell.mass) / (dist_sq + SOFTENING_SQ);
                if let Some(other) = cell.body
                    && other != body_idx
                {
                    let min_sep = MIN_NODE_SPACING + br + nodes[other].radius;
                    if dist < min_sep {
                        force += (min_sep - dist) * COLLISION_STRENGTH;
                    }
                }
                fx += (dx / dist) * force;
                fy += (dy / dist) * force;
            } else {
                for child in cell.children.into_iter().flatten() {
                    stack.push(child);
                }
            }
        }

        (fx, fy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_core::{GraphEdge, GraphNode, IndexState, SourceId};

    fn sample_graph() -> VaultGraph {
        let a = SourceId::new();
        let b = SourceId::new();
        let c = SourceId::new();
        VaultGraph {
            vault_id: VaultId::new(),
            index_generation: IndexGeneration::new(1),
            index_state: IndexState::Ready,
            nodes: vec![
                GraphNode {
                    id: a.to_string(),
                    kind: GraphNodeKind::Note,
                    label: "A".into(),
                    title: Some("Note A".into()),
                    source_id: Some(a),
                    relative_path: Some("A.md".into()),
                    degree: 2,
                },
                GraphNode {
                    id: b.to_string(),
                    kind: GraphNodeKind::Note,
                    label: "B".into(),
                    title: Some("Note B".into()),
                    source_id: Some(b),
                    relative_path: Some("B.md".into()),
                    degree: 1,
                },
                GraphNode {
                    id: c.to_string(),
                    kind: GraphNodeKind::Unresolved,
                    label: "Ghost".into(),
                    title: None,
                    source_id: None,
                    relative_path: Some("Ghost.md".into()),
                    degree: 1,
                },
            ],
            edges: vec![
                GraphEdge {
                    source: a.to_string(),
                    target: b.to_string(),
                    weight: 1,
                },
                GraphEdge {
                    source: a.to_string(),
                    target: c.to_string(),
                    weight: 1,
                },
            ],
            total_notes: 2,
            truncated: false,
        }
    }

    #[test]
    fn simulation_converges_and_sleeps_when_idle() {
        let mut sim = GraphSimulation::default();
        sim.load_graph(sample_graph(), false);
        assert_eq!(sim.nodes.len(), 3);
        assert_eq!(sim.edges.len(), 2);
        assert!(sim.is_neighbor(0, 1));
        assert!(!sim.is_neighbor(1, 2));

        // Nodes should not overlap after warmup.
        let dx = sim.nodes[0].x - sim.nodes[1].x;
        let dy = sim.nodes[0].y - sim.nodes[1].y;
        assert!((dx * dx + dy * dy).sqrt() > 25.0);

        // Stepping eventually cools alpha to 0 so idle graph consumes 0% CPU.
        let mut steps = 0;
        while sim.step() && steps < 1000 {
            steps += 1;
        }
        assert!(!sim.is_active(), "simulation should sleep once settled");
    }

    #[test]
    fn single_click_opens_node_while_drag_moves_node_without_opening() {
        let mut sim = GraphSimulation::default();
        sim.load_graph(sample_graph(), false);
        let vw = 800.0;
        let vh = 600.0;
        sim.fit_if_needed(vw, vh);

        let (nx, ny) = sim
            .camera
            .world_to_screen(sim.nodes[0].x, sim.nodes[0].y, vw, vh);
        let mut interaction = GraphInteraction::default();

        // 1. Single click (tiny 2px jitter <= DRAG_THRESHOLD_PX) opens node 0.
        assert!(interaction.on_mouse_down(&mut sim, nx, ny, vw, vh));
        assert!(!interaction.on_mouse_move(&mut sim, nx + 2.0, ny + 1.0, vw, vh));
        assert_eq!(
            interaction.on_mouse_up(&mut sim, nx + 2.0, ny + 1.0, vw, vh),
            PointerAction::OpenNode(0)
        );

        // 2. Dragging beyond threshold pins & moves node 0, reheats simulation, and does NOT open on release.
        let old_x = sim.nodes[0].x;
        assert!(interaction.on_mouse_down(&mut sim, nx, ny, vw, vh));
        assert!(interaction.on_mouse_move(&mut sim, nx + 60.0, ny + 20.0, vw, vh));
        assert!(interaction.is_dragging_node());
        assert_eq!(sim.pinned_node, Some(0));
        assert!((sim.nodes[0].x - old_x).abs() > 10.0);
        assert!(sim.is_active());

        assert_eq!(
            interaction.on_mouse_up(&mut sim, nx + 60.0, ny + 20.0, vw, vh),
            PointerAction::Changed
        );
        assert_eq!(sim.pinned_node, None);
    }

    #[test]
    fn zoom_at_cursor_preserves_world_point_under_pointer() {
        let mut cam = GraphCamera {
            center_x: 20.0,
            center_y: -15.0,
            zoom: 1.0,
        };
        let sx = 610.0;
        let sy = 240.0;
        let vw = 1000.0;
        let vh = 700.0;
        let before = cam.screen_to_world(sx, sy, vw, vh);
        cam.zoom_at_screen_point(1.4, sx, sy, vw, vh);
        let after = cam.screen_to_world(sx, sy, vw, vh);
        assert!((before.0 - after.0).abs() < 1e-3);
        assert!((before.1 - after.1).abs() < 1e-3);
    }

    #[test]
    fn barnes_hut_handles_large_graph_without_nan() {
        let vault_id = VaultId::new();
        let count = 300usize;
        let mut nodes = Vec::with_capacity(count);
        let mut edges = Vec::new();
        for i in 0..count {
            let sid = SourceId::new();
            nodes.push(GraphNode {
                id: sid.to_string(),
                kind: GraphNodeKind::Note,
                label: format!("Note {i}"),
                title: None,
                source_id: Some(sid),
                relative_path: Some(format!("note-{i}.md")),
                degree: 1,
            });
        }
        for i in 1..count {
            edges.push(GraphEdge {
                source: nodes[i].id.clone(),
                target: nodes[i / 3].id.clone(),
                weight: 1,
            });
        }
        let mut sim = GraphSimulation::default();
        sim.load_graph(
            VaultGraph {
                vault_id,
                index_generation: IndexGeneration::new(1),
                index_state: IndexState::Ready,
                nodes,
                edges,
                total_notes: count as u64,
                truncated: false,
            },
            false,
        );
        for _ in 0..20 {
            sim.step();
        }
        assert!(sim.nodes.iter().all(|n| n.x.is_finite() && n.y.is_finite()));
    }
}
