//! Pure-Rust force-directed graph layout, Barnes-Hut repulsion, camera projection,
//! and click-vs-drag pointer interaction state machine for Weftleaf's Relationship Graph.

use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;

use weftleaf_core::{GraphNodeKind, GraphSettings, IndexGeneration, SourceId, VaultGraph, VaultId};

const GOLDEN_ANGLE: f32 = 2.399_963_2; // pi * (3 - sqrt(5))
const BASE_REPULSION_STRENGTH: f32 = 10500.0;
const SOFTENING_SQ: f32 = 400.0;
const BASE_LINK_STRENGTH: f32 = 0.055;
const BASE_CENTER_GRAVITY: f32 = 0.008;
const BASE_MIN_NODE_SPACING: f32 = 72.0;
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

/// Below this camera zoom level, non-focused node labels are fully hidden so
/// zoomed-out overviews stay clean without overlapping text.
pub const LABEL_FADE_HIDE_ZOOM: f32 = 0.60;
/// At or above this camera zoom level, node labels render at full configured opacity.
pub const LABEL_FADE_FULL_ZOOM: f32 = 0.90;

/// Returns a smooth `[0.0, 1.0]` visibility factor for graph node labels based on camera zoom.
///
/// Applies uniformly to all graph sizes and node degrees so zooming out smoothly fades labels
/// away before they crowd together, while zooming in brings them back cleanly.
pub fn graph_label_zoom_fade(zoom: f32) -> f32 {
    if !zoom.is_finite() || zoom <= LABEL_FADE_HIDE_ZOOM {
        return 0.0;
    }
    if zoom >= LABEL_FADE_FULL_ZOOM {
        return 1.0;
    }
    let t = (zoom - LABEL_FADE_HIDE_ZOOM) / (LABEL_FADE_FULL_ZOOM - LABEL_FADE_HIDE_ZOOM);
    t * t * (3.0 - 2.0 * t)
}

/// Computes the effective opacity `[0.0, 1.0]` for a node label given focus state,
/// configured `text_opacity`, and the zoom-based fade factor.
///
/// The actively hovered/dragged node (`is_focus`) always remains readable at full opacity
/// even when zoomed far out; neighbor, dimmed, and normal labels all respect `zoom_fade`.
pub fn graph_label_alpha(
    base_alpha: f32,
    text_opacity: f32,
    zoom_fade: f32,
    has_focus: bool,
    is_focus: bool,
    is_neighbor: bool,
) -> f32 {
    if is_focus {
        return base_alpha.clamp(0.0, 1.0);
    }
    let zf = zoom_fade.clamp(0.0, 1.0);
    if zf <= 0.0 {
        return 0.0;
    }
    let to = text_opacity.clamp(0.0, 1.0);
    if has_focus {
        if is_neighbor {
            (to.max(0.75) * zf).clamp(0.0, 1.0)
        } else {
            (base_alpha * to * zf).clamp(0.0, 1.0)
        }
    } else {
        (base_alpha * to * zf).clamp(0.0, 1.0)
    }
}

/// Screen-space bounding box (with breathing padding) used to prevent node labels
/// from painting directly on top of higher-priority labels at intermediate zoom levels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelRect {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

impl LabelRect {
    pub fn from_centered_label(
        center_x: f32,
        top_y: f32,
        width: f32,
        height: f32,
        pad_x: f32,
        pad_y: f32,
    ) -> Self {
        let half_w = width.max(0.0) * 0.5 + pad_x.max(0.0);
        let py = pad_y.max(0.0);
        Self {
            min_x: center_x - half_w,
            min_y: top_y - py,
            max_x: center_x + half_w,
            max_y: top_y + height.max(0.0) + py,
        }
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_y < other.max_y
            && self.max_y > other.min_y
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimNodeKind {
    Note,
    Unresolved,
    Tag,
    Attachment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphFilterOptions {
    pub query: String,
    pub show_tags: bool,
    pub show_attachments: bool,
    pub existing_only: bool,
    pub show_orphans: bool,
}

impl Default for GraphFilterOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            show_tags: false,
            show_attachments: false,
            existing_only: false,
            show_orphans: true,
        }
    }
}

impl GraphFilterOptions {
    pub fn from_settings(settings: &GraphSettings, query: String) -> Self {
        Self {
            query,
            show_tags: settings.show_tags,
            show_attachments: settings.show_attachments,
            existing_only: settings.existing_only,
            show_orphans: settings.show_orphans,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimForces {
    pub center_force: f32,
    pub repel_force: f32,
    pub link_force: f32,
    pub link_distance: f32,
}

impl Default for SimForces {
    fn default() -> Self {
        let d = GraphSettings::default();
        Self {
            center_force: d.center_force,
            repel_force: d.repel_force,
            link_force: d.link_force,
            link_distance: d.link_distance,
        }
    }
}

impl SimForces {
    pub fn from_settings(settings: &GraphSettings) -> Self {
        Self {
            center_force: settings.center_force,
            repel_force: settings.repel_force,
            link_force: settings.link_force,
            link_distance: settings.link_distance,
        }
    }

    fn repulsion_strength(&self) -> f32 {
        (self.repel_force / 10.0).max(0.0) * BASE_REPULSION_STRENGTH
    }

    fn min_node_spacing(&self) -> f32 {
        if self.repel_force <= 0.01 {
            16.0
        } else {
            (self.repel_force / 10.0).clamp(0.25, 1.8) * BASE_MIN_NODE_SPACING
        }
    }

    fn link_strength(&self) -> f32 {
        (self.link_force / 0.70).max(0.0) * BASE_LINK_STRENGTH
    }

    fn center_gravity(&self) -> f32 {
        (self.center_force / 0.50).max(0.0) * BASE_CENTER_GRAVITY
    }
}

#[derive(Debug, Clone)]
pub struct SimNode {
    pub id: String,
    pub kind: SimNodeKind,
    pub label: String,
    pub title: Option<String>,
    pub source_id: Option<SourceId>,
    pub relative_path: Option<String>,
    pub tags: Vec<String>,
    pub degree: u32,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub radius: f32,
}

impl SimNode {
    pub fn world_radius(kind: SimNodeKind, degree: u32) -> f32 {
        let d = (degree as f32).sqrt();
        match kind {
            SimNodeKind::Note => (4.2 + d * 1.5).clamp(4.2, 9.8),
            SimNodeKind::Unresolved => (3.8 + d * 0.85).clamp(3.8, 6.2),
            SimNodeKind::Tag => (4.0 + d * 1.1).clamp(4.0, 7.6),
            SimNodeKind::Attachment => (3.8 + d * 0.85).clamp(3.8, 6.4),
        }
    }

    pub fn screen_radius(&self, zoom: f32, size_scale: f32) -> f32 {
        (self.radius * size_scale * zoom).clamp(2.4, 42.0)
    }
}

/// Evaluates an Obsidian-style graph filter / color-group query against a node.
///
/// Supported space-separated AND clauses (case-insensitive):
/// - `path:<substr>` — matches `relative_path`
/// - `file:<substr>` — matches `label` or file name
/// - `tag:<tag>` or `#<tag>` — matches any attached tag (or tag node label)
/// - plain text — matches `label`, `title`, `relative_path`, or any tag
pub fn matches_graph_query(node: &SimNode, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }

    for token in trimmed.split_whitespace() {
        let tok_lower = token.to_lowercase();
        let matched = if let Some(rest) = tok_lower.strip_prefix("path:") {
            let needle = rest.trim();
            if needle.is_empty() {
                true
            } else {
                node.relative_path
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(needle))
            }
        } else if let Some(rest) = tok_lower.strip_prefix("file:") {
            let needle = rest.trim();
            if needle.is_empty() {
                true
            } else {
                node.label.to_lowercase().contains(needle)
                    || node
                        .relative_path
                        .as_deref()
                        .and_then(|p| p.rsplit('/').next())
                        .is_some_and(|name| name.to_lowercase().contains(needle))
            }
        } else if let Some(rest) = tok_lower
            .strip_prefix("tag:")
            .or_else(|| tok_lower.strip_prefix('#'))
        {
            let needle = rest.trim_start_matches('#').trim();
            if needle.is_empty() {
                node.kind == SimNodeKind::Tag || !node.tags.is_empty()
            } else {
                (node.kind == SimNodeKind::Tag
                    && node
                        .label
                        .trim_start_matches('#')
                        .to_lowercase()
                        .contains(needle))
                    || node
                        .tags
                        .iter()
                        .any(|t| t.trim_start_matches('#').to_lowercase().contains(needle))
            }
        } else {
            node.label.to_lowercase().contains(&tok_lower)
                || node
                    .title
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&tok_lower))
                || node
                    .relative_path
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(&tok_lower))
                || node
                    .tags
                    .iter()
                    .any(|t| t.to_lowercase().contains(&tok_lower))
        };

        if !matched {
            return false;
        }
    }

    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimEdge {
    pub a: usize,
    pub b: usize,
    pub weight: u32,
    pub bidirectional: bool,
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

#[derive(Debug)]
pub struct GraphSimulation {
    pub vault_id: Option<VaultId>,
    pub index_generation: Option<IndexGeneration>,
    pub total_notes: u64,
    pub truncated: bool,
    pub nodes: Vec<SimNode>,
    pub edges: Vec<SimEdge>,
    adjacency: Vec<Vec<usize>>,
    pub camera: GraphCamera,
    pub forces: SimForces,
    pub node_size_scale: f32,
    pub alpha: f32,
    pub pinned_node: Option<usize>,
    pub needs_initial_fit: bool,
}

impl Default for GraphSimulation {
    fn default() -> Self {
        Self {
            vault_id: None,
            index_generation: None,
            total_notes: 0,
            truncated: false,
            nodes: Vec::new(),
            edges: Vec::new(),
            adjacency: Vec::new(),
            camera: GraphCamera::default(),
            forces: SimForces::default(),
            node_size_scale: 1.0,
            alpha: 0.0,
            pinned_node: None,
            needs_initial_fit: false,
        }
    }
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

    /// Updates force & visual radius scale parameters from user settings and reheats
    /// the simulation when any physics force changed.
    pub fn apply_settings(&mut self, settings: &GraphSettings) -> bool {
        let next_forces = SimForces::from_settings(settings);
        let forces_changed = next_forces != self.forces;
        self.forces = next_forces;
        self.node_size_scale = settings.node_size;
        if forces_changed && !self.nodes.is_empty() {
            self.reheat(0.45);
        }
        forces_changed
    }

    /// Convenience wrapper for tests that loads a `VaultGraph` with default filter options.
    #[cfg(test)]
    pub fn load_graph(&mut self, graph: VaultGraph, preserve_positions: bool) {
        self.apply_graph_snapshot(&graph, &GraphFilterOptions::default(), preserve_positions);
    }

    /// Projects a raw `VaultGraph` snapshot through client-side filter options (`tags`,
    /// `attachments`, `existing_only`, `show_orphans`, and search `query`), preserving
    /// coordinates for surviving nodes and running a fast warmup layout when new.
    pub fn apply_graph_snapshot(
        &mut self,
        graph: &VaultGraph,
        filter: &GraphFilterOptions,
        preserve_positions: bool,
    ) {
        struct DraftNode {
            id: String,
            kind: SimNodeKind,
            label: String,
            title: Option<String>,
            source_id: Option<SourceId>,
            relative_path: Option<String>,
            tags: Vec<String>,
        }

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

        // 1. Collect candidate nodes (existing notes, optional unresolved, optional tags & attachments).
        let mut draft_nodes: Vec<DraftNode> = Vec::with_capacity(graph.nodes.len());
        let mut raw_edges: Vec<(String, String, u32, bool)> = Vec::with_capacity(graph.edges.len());
        let mut tag_nodes_seen: HashSet<String> = HashSet::new();
        let mut attachment_nodes_seen: HashSet<String> = HashSet::new();

        for raw in &graph.nodes {
            if filter.existing_only && raw.kind == GraphNodeKind::Unresolved {
                continue;
            }
            let kind = match raw.kind {
                GraphNodeKind::Note => SimNodeKind::Note,
                GraphNodeKind::Unresolved => SimNodeKind::Unresolved,
            };
            draft_nodes.push(DraftNode {
                id: raw.id.clone(),
                kind,
                label: raw.label.clone(),
                title: raw.title.clone(),
                source_id: raw.source_id,
                relative_path: raw.relative_path.clone(),
                tags: raw.tags.clone(),
            });

            if filter.show_tags && raw.kind == GraphNodeKind::Note {
                for tag in &raw.tags {
                    let clean = tag.trim().trim_start_matches('#');
                    if clean.is_empty() {
                        continue;
                    }
                    let tag_key = clean.to_lowercase();
                    let tag_id = format!("tag:{tag_key}");
                    if tag_nodes_seen.insert(tag_key) {
                        draft_nodes.push(DraftNode {
                            id: tag_id.clone(),
                            kind: SimNodeKind::Tag,
                            label: format!("#{clean}"),
                            title: None,
                            source_id: None,
                            relative_path: None,
                            tags: vec![clean.to_string()],
                        });
                    }
                    raw_edges.push((raw.id.clone(), tag_id, 1, false));
                }
            }

            if filter.show_attachments && raw.kind == GraphNodeKind::Note {
                for att in &raw.attachments {
                    let clean = att.trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let att_key = clean.to_lowercase();
                    let att_id = format!("attachment:{att_key}");
                    if attachment_nodes_seen.insert(att_key) {
                        let label = clean.rsplit('/').next().unwrap_or(clean).to_string();
                        draft_nodes.push(DraftNode {
                            id: att_id.clone(),
                            kind: SimNodeKind::Attachment,
                            label,
                            title: None,
                            source_id: None,
                            relative_path: Some(clean.to_string()),
                            tags: Vec::new(),
                        });
                    }
                    raw_edges.push((raw.id.clone(), att_id, 1, false));
                }
            }
        }

        for edge in &graph.edges {
            raw_edges.push((
                edge.source.clone(),
                edge.target.clone(),
                edge.weight,
                edge.bidirectional,
            ));
        }

        // 2. Apply search query filter when non-empty.
        if !filter.query.trim().is_empty() {
            let query = filter.query.as_str();
            draft_nodes.retain(|d| {
                let probe = SimNode {
                    id: d.id.clone(),
                    kind: d.kind,
                    label: d.label.clone(),
                    title: d.title.clone(),
                    source_id: d.source_id,
                    relative_path: d.relative_path.clone(),
                    tags: d.tags.clone(),
                    degree: 0,
                    x: 0.0,
                    y: 0.0,
                    vx: 0.0,
                    vy: 0.0,
                    radius: 4.0,
                };
                matches_graph_query(&probe, query)
            });
        }

        // 3. Recompute edges & degrees on the remaining nodes, then drop orphans if requested.
        let mut kept_ids: HashSet<String> = draft_nodes.iter().map(|d| d.id.clone()).collect();
        let mut filtered_edges: Vec<(String, String, u32, bool)> = raw_edges
            .into_iter()
            .filter(|(a, b, _, _)| a != b && kept_ids.contains(a) && kept_ids.contains(b))
            .collect();

        let mut degrees: HashMap<String, u32> = HashMap::new();
        for (a, b, _, _) in &filtered_edges {
            *degrees.entry(a.clone()).or_insert(0) += 1;
            *degrees.entry(b.clone()).or_insert(0) += 1;
        }

        if !filter.show_orphans {
            draft_nodes.retain(|d| degrees.get(&d.id).copied().unwrap_or(0) > 0);
            kept_ids = draft_nodes.iter().map(|d| d.id.clone()).collect();
            filtered_edges.retain(|(a, b, _, _)| kept_ids.contains(a) && kept_ids.contains(b));
        }

        let n = draft_nodes.len();
        let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(n);
        let mut nodes = Vec::with_capacity(n);
        let mut new_indices = Vec::new();

        // Place higher-degree hubs closer to the center on a deterministic golden-angle spiral.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&i, &j| {
            let di = degrees.get(&draft_nodes[i].id).copied().unwrap_or(0);
            let dj = degrees.get(&draft_nodes[j].id).copied().unwrap_or(0);
            dj.cmp(&di)
                .then_with(|| draft_nodes[i].id.cmp(&draft_nodes[j].id))
        });
        let mut rank_of = vec![0usize; n];
        for (rank, &idx) in order.iter().enumerate() {
            rank_of[idx] = rank;
        }

        let mut preserved_count = 0usize;
        for (idx, raw) in draft_nodes.into_iter().enumerate() {
            let degree = degrees.get(&raw.id).copied().unwrap_or(0);
            let radius = SimNode::world_radius(raw.kind, degree);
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
                tags: raw.tags,
                degree,
                x,
                y,
                vx: 0.0,
                vy: 0.0,
                radius,
            });
        }

        let mut edges = Vec::with_capacity(filtered_edges.len());
        let mut adjacency = vec![Vec::new(); n];
        for (src, dst, weight, bidirectional) in filtered_edges {
            if let (Some(&a), Some(&b)) = (id_to_idx.get(&src), id_to_idx.get(&dst))
                && a != b
            {
                edges.push(SimEdge {
                    a,
                    b,
                    weight,
                    bidirectional,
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
            self.alpha = self.alpha.max(0.32);
        } else {
            self.alpha = self.alpha.max(0.10);
        }
    }

    /// Re-seeds nodes into a compact spiral and runs the physics simulation live from `alpha = 1.0`
    /// without synchronous warmup so the user can watch the graph animate into equilibrium.
    pub fn animate_layout(&mut self, viewport_w: f32, viewport_h: f32) {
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
            let dist = 16.0 * (r + 0.5).sqrt();
            let angle = r * GOLDEN_ANGLE + jitter * 0.25 * TAU;
            self.nodes[idx].x = dist * angle.cos();
            self.nodes[idx].y = dist * angle.sin();
            self.nodes[idx].vx = 0.0;
            self.nodes[idx].vy = 0.0;
        }
        self.pinned_node = None;
        self.alpha = 1.0;
        if viewport_w > 16.0 && viewport_h > 16.0 {
            self.camera.center_x = 0.0;
            self.camera.center_y = 0.0;
            self.needs_initial_fit = false;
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

        let repulsion_strength = self.forces.repulsion_strength();
        let min_node_spacing = self.forces.min_node_spacing();
        let link_strength = self.forces.link_strength();
        let link_rest_length = self.forces.link_distance;
        let center_gravity = self.forces.center_gravity();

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
                    let mut force = repulsion_strength / (dist_sq + SOFTENING_SQ);
                    let min_sep = min_node_spacing + self.nodes[i].radius + self.nodes[j].radius;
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
                let (rx, ry) =
                    tree.compute_repulsion(i, &self.nodes, repulsion_strength, min_node_spacing);
                fx[i] += rx;
                fy[i] += ry;
            }
        }

        // 2. Spring attraction along edges.
        if link_strength > 0.0 {
            for edge in &self.edges {
                let a = edge.a;
                let b = edge.b;
                let dx = self.nodes[b].x - self.nodes[a].x;
                let dy = self.nodes[b].y - self.nodes[a].y;
                let dist = (dx * dx + dy * dy).sqrt().max(1e-3);
                let deg_min = self.nodes[a].degree.min(self.nodes[b].degree).max(1) as f32;
                let hub_pad = ((self.nodes[a].degree + self.nodes[b].degree) as f32).sqrt() * 8.0;
                let rest_len = link_rest_length + hub_pad;
                let strength = link_strength / deg_min.sqrt();
                let displacement = dist - rest_len;
                let pull = displacement * strength;
                let ux = dx / dist;
                let uy = dy / dist;
                fx[a] += ux * pull;
                fy[a] += uy * pull;
                fx[b] -= ux * pull;
                fy[b] -= uy * pull;
            }
        }

        // 3. Gentle center gravity (slightly stronger for isolated nodes so they stay nicely framed).
        if center_gravity > 0.0 {
            for i in 0..n {
                let gravity = if self.nodes[i].degree == 0 {
                    center_gravity * 1.4
                } else {
                    center_gravity
                };
                fx[i] -= self.nodes[i].x * gravity;
                fy[i] -= self.nodes[i].y * gravity;
            }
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
            let hit_r =
                (node.screen_radius(self.camera.zoom, self.node_size_scale) + 6.0).max(12.0);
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
        nodes: &[SimNode],
        repulsion_strength: f32,
        min_node_spacing: f32,
    ) -> (f32, f32) {
        let bx = nodes[body_idx].x;
        let by = nodes[body_idx].y;
        let br = nodes[body_idx].radius;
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
                let mut force = (repulsion_strength * cell.mass) / (dist_sq + SOFTENING_SQ);
                if let Some(other) = cell.body
                    && other != body_idx
                {
                    let min_sep = min_node_spacing + br + nodes[other].radius;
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
                    relative_path: Some("notes/A.md".into()),
                    degree: 2,
                    tags: vec!["rust".into(), "graph".into()],
                    attachments: vec!["assets/diagram.png".into()],
                },
                GraphNode {
                    id: b.to_string(),
                    kind: GraphNodeKind::Note,
                    label: "B".into(),
                    title: Some("Note B".into()),
                    source_id: Some(b),
                    relative_path: Some("B.md".into()),
                    degree: 1,
                    tags: vec![],
                    attachments: vec![],
                },
                GraphNode {
                    id: c.to_string(),
                    kind: GraphNodeKind::Unresolved,
                    label: "Ghost".into(),
                    title: None,
                    source_id: None,
                    relative_path: Some("Ghost.md".into()),
                    degree: 1,
                    tags: vec![],
                    attachments: vec![],
                },
            ],
            edges: vec![
                GraphEdge {
                    source: a.to_string(),
                    target: b.to_string(),
                    weight: 1,
                    bidirectional: false,
                },
                GraphEdge {
                    source: a.to_string(),
                    target: c.to_string(),
                    weight: 1,
                    bidirectional: false,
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
                tags: vec![],
                attachments: vec![],
            });
        }
        for i in 1..count {
            edges.push(GraphEdge {
                source: nodes[i].id.clone(),
                target: nodes[i / 3].id.clone(),
                weight: 1,
                bidirectional: false,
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

    #[test]
    fn filter_options_control_unresolved_orphans_tags_attachments_and_query() {
        let mut graph = sample_graph();
        let orphan_id = SourceId::new();
        graph.nodes.push(GraphNode {
            id: orphan_id.to_string(),
            kind: GraphNodeKind::Note,
            label: "Orphan".into(),
            title: Some("Lonely Note".into()),
            source_id: Some(orphan_id),
            relative_path: Some("archive/Orphan.md".into()),
            degree: 0,
            tags: vec!["solo".into()],
            attachments: vec![],
        });

        let mut sim = GraphSimulation::default();

        // 1. Existing-only hides Ghost.
        sim.apply_graph_snapshot(
            &graph,
            &GraphFilterOptions {
                existing_only: true,
                show_orphans: true,
                ..GraphFilterOptions::default()
            },
            false,
        );
        assert!(sim.nodes.iter().all(|n| n.kind != SimNodeKind::Unresolved));
        assert_eq!(sim.nodes.len(), 3);

        // 2. Hiding orphans drops the degree-0 node.
        sim.apply_graph_snapshot(
            &graph,
            &GraphFilterOptions {
                existing_only: true,
                show_orphans: false,
                ..GraphFilterOptions::default()
            },
            true,
        );
        assert_eq!(sim.nodes.len(), 2);
        assert!(sim.nodes.iter().all(|n| n.label != "Orphan"));

        // 3. Showing tags & attachments synthesizes tag and attachment nodes + incident edges.
        sim.apply_graph_snapshot(
            &graph,
            &GraphFilterOptions {
                show_tags: true,
                show_attachments: true,
                show_orphans: true,
                ..GraphFilterOptions::default()
            },
            true,
        );
        assert!(
            sim.nodes
                .iter()
                .any(|n| n.kind == SimNodeKind::Tag && n.label == "#rust")
        );
        assert!(
            sim.nodes
                .iter()
                .any(|n| n.kind == SimNodeKind::Attachment && n.label == "diagram.png")
        );

        // 4. Query syntax matches path:, #tag, and plain text.
        let note_a = sim.nodes.iter().find(|n| n.label == "A").unwrap();
        assert!(matches_graph_query(note_a, "path:notes"));
        assert!(matches_graph_query(note_a, "#rust"));
        assert!(matches_graph_query(note_a, "tag:graph path:notes"));
        assert!(!matches_graph_query(note_a, "path:archive"));
    }

    #[test]
    fn animate_layout_reheats_to_full_alpha_and_remains_finite() {
        let mut sim = GraphSimulation::default();
        sim.load_graph(sample_graph(), false);
        let settings = GraphSettings {
            repel_force: 18.0,
            link_distance: 250.0,
            ..GraphSettings::default()
        };
        assert!(sim.apply_settings(&settings));
        sim.animate_layout(1000.0, 700.0);
        assert!((sim.alpha - 1.0).abs() < 1e-6);
        for _ in 0..30 {
            sim.step();
        }
        assert!(sim.nodes.iter().all(|n| n.x.is_finite() && n.y.is_finite()));
    }

    #[test]
    fn label_zoom_fade_hides_when_zoomed_out_and_ramps_smoothly() {
        assert_eq!(graph_label_zoom_fade(f32::NAN), 0.0);
        assert_eq!(graph_label_zoom_fade(-1.0), 0.0);
        assert_eq!(graph_label_zoom_fade(MIN_ZOOM), 0.0);
        assert_eq!(graph_label_zoom_fade(LABEL_FADE_HIDE_ZOOM), 0.0);
        assert_eq!(graph_label_zoom_fade(LABEL_FADE_FULL_ZOOM), 1.0);
        assert_eq!(graph_label_zoom_fade(1.5), 1.0);

        let mid_low = graph_label_zoom_fade(0.68);
        let mid = graph_label_zoom_fade(0.75);
        let mid_high = graph_label_zoom_fade(0.82);
        assert!(mid_low > 0.0 && mid_low < mid);
        assert!((mid - 0.5).abs() < 1e-4);
        assert!(mid < mid_high && mid_high < 1.0);
    }

    #[test]
    fn label_alpha_keeps_focused_node_visible_while_hiding_others_when_zoomed_out() {
        let zoomed_out = graph_label_zoom_fade(0.45);
        assert_eq!(zoomed_out, 0.0);

        // Focused node stays fully visible even when zoomed far out or text_opacity is 0.
        assert_eq!(
            graph_label_alpha(1.0, 0.0, zoomed_out, true, true, false),
            1.0
        );
        // Normal, neighbor, and dimmed nodes all hide cleanly when zoomed out.
        assert_eq!(
            graph_label_alpha(1.0, 0.85, zoomed_out, false, false, false),
            0.0
        );
        assert_eq!(
            graph_label_alpha(1.0, 0.85, zoomed_out, true, false, true),
            0.0
        );
        assert_eq!(
            graph_label_alpha(0.18, 0.85, zoomed_out, true, false, false),
            0.0
        );

        // When zoomed in, normal/neighbor/dimmed labels respect text_opacity.
        let zoomed_in = graph_label_zoom_fade(1.0);
        assert_eq!(zoomed_in, 1.0);
        assert!((graph_label_alpha(1.0, 0.85, zoomed_in, false, false, false) - 0.85).abs() < 1e-5);
        assert!((graph_label_alpha(1.0, 0.50, zoomed_in, true, false, true) - 0.75).abs() < 1e-5);
        assert!((graph_label_alpha(0.20, 0.85, zoomed_in, true, false, false) - 0.17).abs() < 1e-5);
    }

    #[test]
    fn label_rect_detects_overlap_with_padding() {
        let a = LabelRect::from_centered_label(100.0, 50.0, 60.0, 14.0, 4.0, 2.0);
        let overlapping = LabelRect::from_centered_label(140.0, 54.0, 60.0, 14.0, 4.0, 2.0);
        let separate_x = LabelRect::from_centered_label(180.0, 50.0, 60.0, 14.0, 4.0, 2.0);
        let separate_y = LabelRect::from_centered_label(100.0, 72.0, 60.0, 14.0, 4.0, 2.0);

        assert!(a.overlaps(&overlapping));
        assert!(!a.overlaps(&separate_x));
        assert!(!a.overlaps(&separate_y));
    }
}
