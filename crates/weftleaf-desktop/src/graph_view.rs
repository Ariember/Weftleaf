//! Native GPUI Relationship Graph view (`关系图谱`) with force-directed layout,
//! node dragging, hover spotlight highlighting, zoom/pan, single-click note opening,
//! and an Obsidian-style floating right-side settings panel.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, BorderStyle, Bounds, ContentMask, Context, Corners,
    CursorStyle, Edges, Entity, Font, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, PathBuilder,
    Pixels, ScrollDelta, ScrollEvent, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TextAlign, TextRun, Window, canvas, div, point, px, quad, rgb, size,
    transparent_black,
};
use weftleaf_core::{
    CoreError, GRAPH_CENTER_FORCE_MAX, GRAPH_CENTER_FORCE_MIN, GRAPH_LINK_DISTANCE_MAX,
    GRAPH_LINK_DISTANCE_MIN, GRAPH_LINK_FORCE_MAX, GRAPH_LINK_FORCE_MIN, GRAPH_LINK_THICKNESS_MAX,
    GRAPH_LINK_THICKNESS_MIN, GRAPH_MAX_COLOR_GROUPS, GRAPH_NODE_SIZE_MAX, GRAPH_NODE_SIZE_MIN,
    GRAPH_REPEL_FORCE_MAX, GRAPH_REPEL_FORCE_MIN, GRAPH_TEXT_OPACITY_MAX, GRAPH_TEXT_OPACITY_MIN,
    GraphColorGroup, GraphSettings, IndexState, SourceId, VaultGraph, VaultGraphRequest,
};

use crate::graph_sim::{
    GraphCamera, GraphFilterOptions, GraphInteraction, GraphSimulation, LabelRect, PointerAction,
    SimNodeKind, graph_label_alpha, graph_label_zoom_fade, matches_graph_query,
};
use crate::icons::{WeftleafIcon, compact_icon_button, icon_size, labeled_icon_button, sized_icon};
use crate::theme::{WeftleafPalette, radius};
use crate::ui::elevation;
use crate::view_models::{ActiveOverlay, NavTarget};
use crate::views::WeftleafApp;

/// Curated 10-color swatch palette for Graph Color Groups (`颜色组`), tuned for both
/// light and dark canvases.
const COLOR_GROUP_SWATCHES: &[(&str, &str)] = &[
    ("#7C5CFA", "紫罗兰"),
    ("#3B82F6", "钴蓝"),
    ("#06B6D4", "青色"),
    ("#10B981", "翠绿"),
    ("#84CC16", "青柠"),
    ("#F59E0B", "琥珀"),
    ("#F97316", "暖橙"),
    ("#EF4444", "朱红"),
    ("#EC4899", "玫粉"),
    ("#64748B", "石板灰"),
];

pub struct ColorGroupInputEntry {
    pub input: Entity<InputState>,
    pub _sub: Subscription,
}

pub struct GraphViewState {
    pub sim: GraphSimulation,
    pub interaction: GraphInteraction,
    pub raw_graph: Option<VaultGraph>,
    pub canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub settings_open: bool,
    pub sec_filters_open: bool,
    pub sec_groups_open: bool,
    pub sec_display_open: bool,
    pub sec_forces_open: bool,
    pub active_color_picker: Option<usize>,
    pub search_input: Entity<InputState>,
    pub group_inputs: Vec<ColorGroupInputEntry>,
    pub slider_text_opacity: Entity<SliderState>,
    pub slider_node_size: Entity<SliderState>,
    pub slider_link_thickness: Entity<SliderState>,
    pub slider_center_force: Entity<SliderState>,
    pub slider_repel_force: Entity<SliderState>,
    pub slider_link_force: Entity<SliderState>,
    pub slider_link_distance: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
    pub loading: bool,
    pub frame_scheduled: bool,
    pub error: Option<CoreError>,
    pub latest_seq: u64,
}

impl GraphViewState {
    pub fn new(
        initial: &GraphSettings,
        window: &mut Window,
        cx: &mut Context<WeftleafApp>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索文件..."));

        let slider_text_opacity = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_TEXT_OPACITY_MIN)
                .max(GRAPH_TEXT_OPACITY_MAX)
                .step(0.01)
                .default_value(initial.text_opacity)
        });
        let slider_node_size = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_NODE_SIZE_MIN)
                .max(GRAPH_NODE_SIZE_MAX)
                .step(0.05)
                .default_value(initial.node_size)
        });
        let slider_link_thickness = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_LINK_THICKNESS_MIN)
                .max(GRAPH_LINK_THICKNESS_MAX)
                .step(0.05)
                .default_value(initial.link_thickness)
        });
        let slider_center_force = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_CENTER_FORCE_MIN)
                .max(GRAPH_CENTER_FORCE_MAX)
                .step(0.01)
                .default_value(initial.center_force)
        });
        let slider_repel_force = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_REPEL_FORCE_MIN)
                .max(GRAPH_REPEL_FORCE_MAX)
                .step(0.25)
                .default_value(initial.repel_force)
        });
        let slider_link_force = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_LINK_FORCE_MIN)
                .max(GRAPH_LINK_FORCE_MAX)
                .step(0.01)
                .default_value(initial.link_force)
        });
        let slider_link_distance = cx.new(|_| {
            SliderState::new()
                .min(GRAPH_LINK_DISTANCE_MIN)
                .max(GRAPH_LINK_DISTANCE_MAX)
                .step(5.0)
                .default_value(initial.link_distance)
        });

        let mut subs = Vec::with_capacity(8);

        subs.push(
            cx.subscribe_in(&search_input, window, |view, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    view.reapply_graph_filter(true, window, cx);
                }
            }),
        );

        subs.push(cx.subscribe_in(
            &slider_text_opacity,
            window,
            |view, _, event: &SliderEvent, _, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.text_opacity = val
                        .end()
                        .clamp(GRAPH_TEXT_OPACITY_MIN, GRAPH_TEXT_OPACITY_MAX);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.text_opacity = val
                        .end()
                        .clamp(GRAPH_TEXT_OPACITY_MIN, GRAPH_TEXT_OPACITY_MAX);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_node_size,
            window,
            |view, _, event: &SliderEvent, _, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.node_size =
                        val.end().clamp(GRAPH_NODE_SIZE_MIN, GRAPH_NODE_SIZE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.node_size =
                        val.end().clamp(GRAPH_NODE_SIZE_MIN, GRAPH_NODE_SIZE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_link_thickness,
            window,
            |view, _, event: &SliderEvent, _, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.link_thickness = val
                        .end()
                        .clamp(GRAPH_LINK_THICKNESS_MIN, GRAPH_LINK_THICKNESS_MAX);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.link_thickness = val
                        .end()
                        .clamp(GRAPH_LINK_THICKNESS_MIN, GRAPH_LINK_THICKNESS_MAX);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_center_force,
            window,
            |view, _, event: &SliderEvent, window, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.center_force = val
                        .end()
                        .clamp(GRAPH_CENTER_FORCE_MIN, GRAPH_CENTER_FORCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.center_force = val
                        .end()
                        .clamp(GRAPH_CENTER_FORCE_MIN, GRAPH_CENTER_FORCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_repel_force,
            window,
            |view, _, event: &SliderEvent, window, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.repel_force = val
                        .end()
                        .clamp(GRAPH_REPEL_FORCE_MIN, GRAPH_REPEL_FORCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.repel_force = val
                        .end()
                        .clamp(GRAPH_REPEL_FORCE_MIN, GRAPH_REPEL_FORCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_link_force,
            window,
            |view, _, event: &SliderEvent, window, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.link_force =
                        val.end().clamp(GRAPH_LINK_FORCE_MIN, GRAPH_LINK_FORCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.link_force =
                        val.end().clamp(GRAPH_LINK_FORCE_MIN, GRAPH_LINK_FORCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_link_distance,
            window,
            |view, _, event: &SliderEvent, window, cx| match *event {
                SliderEvent::Change(val) => {
                    view.user_config.graph.link_distance = val
                        .end()
                        .clamp(GRAPH_LINK_DISTANCE_MIN, GRAPH_LINK_DISTANCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    view.user_config.graph.link_distance = val
                        .end()
                        .clamp(GRAPH_LINK_DISTANCE_MIN, GRAPH_LINK_DISTANCE_MAX);
                    view.graph.sim.apply_settings(&view.user_config.graph);
                    view.schedule_graph_frame_if_needed(window, cx);
                    view.persist_user_config(cx);
                    cx.notify();
                }
            },
        ));

        let mut sim = GraphSimulation::default();
        sim.apply_settings(initial);

        Self {
            sim,
            interaction: GraphInteraction::default(),
            raw_graph: None,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            settings_open: false,
            sec_filters_open: true,
            sec_groups_open: true,
            sec_display_open: true,
            sec_forces_open: true,
            active_color_picker: None,
            search_input,
            group_inputs: Vec::new(),
            slider_text_opacity,
            slider_node_size,
            slider_link_thickness,
            slider_center_force,
            slider_repel_force,
            slider_link_force,
            slider_link_distance,
            _subscriptions: subs,
            loading: false,
            frame_scheduled: false,
            error: None,
            latest_seq: 0,
        }
    }

    pub fn reset_for_vault_switch(&mut self) {
        self.sim.clear();
        self.interaction.reset();
        self.raw_graph = None;
        self.active_color_picker = None;
        self.loading = false;
        self.frame_scheduled = false;
        self.error = None;
        self.latest_seq = self.latest_seq.saturating_add(1);
    }

    fn viewport_size(&self) -> (f32, f32) {
        let b = self.canvas_bounds.get();
        (f32::from(b.size.width), f32::from(b.size.height))
    }

    fn local_coords(&self, window_pos: gpui_kit::Point<Pixels>) -> (f32, f32) {
        let b = self.canvas_bounds.get();
        (
            f32::from(window_pos.x - b.origin.x),
            f32::from(window_pos.y - b.origin.y),
        )
    }
}

struct DrawNode {
    wx: f32,
    wy: f32,
    world_radius: f32,
    label: SharedString,
    kind: SimNodeKind,
    custom_color: Option<Hsla>,
    is_focus: bool,
    is_neighbor: bool,
    is_current_doc: bool,
    degree: u32,
}

struct DrawEdge {
    a: usize,
    b: usize,
    bidirectional: bool,
    highlighted: bool,
}

struct GraphDrawData {
    palette: WeftleafPalette,
    camera: GraphCamera,
    needs_initial_fit: bool,
    has_focus: bool,
    show_arrows: bool,
    text_opacity: f32,
    node_size: f32,
    link_thickness: f32,
    nodes: Vec<DrawNode>,
    edges: Vec<DrawEdge>,
}

struct GraphColors {
    edge_normal: Hsla,
    edge_dimmed: Hsla,
    edge_highlight: Hsla,
    node_note: Hsla,
    node_note_neighbor: Hsla,
    node_note_dimmed: Hsla,
    node_ghost: Hsla,
    node_ghost_neighbor: Hsla,
    node_ghost_dimmed: Hsla,
    node_tag: Hsla,
    node_tag_neighbor: Hsla,
    node_tag_dimmed: Hsla,
    node_attachment: Hsla,
    node_attachment_neighbor: Hsla,
    node_attachment_dimmed: Hsla,
    node_focus: Hsla,
    node_focus_halo: Hsla,
    label_note: Hsla,
    label_ghost: Hsla,
    label_neighbor: Hsla,
    label_focus: Hsla,
    label_dimmed: Hsla,
    current_ring: Hsla,
}

impl GraphColors {
    fn for_palette(p: WeftleafPalette) -> Self {
        if p.is_dark {
            let focus: Hsla = rgb(0x9B82FF).into();
            let tag: Hsla = rgb(0x34D399).into();
            let att: Hsla = rgb(0xF59E0B).into();
            Self {
                edge_normal: Hsla::from(rgb(0x6E788A)).opacity(0.28),
                edge_dimmed: Hsla::from(rgb(0x6E788A)).opacity(0.08),
                edge_highlight: focus.opacity(0.82),
                node_note: rgb(0x9BA6B8).into(),
                node_note_neighbor: rgb(0xE2E8F0).into(),
                node_note_dimmed: Hsla::from(rgb(0x9BA6B8)).opacity(0.16),
                node_ghost: rgb(0x4A5464).into(),
                node_ghost_neighbor: rgb(0x8894A8).into(),
                node_ghost_dimmed: Hsla::from(rgb(0x4A5464)).opacity(0.22),
                node_tag: tag,
                node_tag_neighbor: rgb(0x6EE7B7).into(),
                node_tag_dimmed: tag.opacity(0.18),
                node_attachment: att,
                node_attachment_neighbor: rgb(0xFCD34D).into(),
                node_attachment_dimmed: att.opacity(0.18),
                node_focus: focus,
                node_focus_halo: focus.opacity(0.22),
                label_note: rgb(0xCBD5E1).into(),
                label_ghost: rgb(0x7E8A9D).into(),
                label_neighbor: rgb(0xF1F5F9).into(),
                label_focus: rgb(0xFFFFFF).into(),
                label_dimmed: Hsla::from(rgb(0xCBD5E1)).opacity(0.16),
                current_ring: p.accent,
            }
        } else {
            let focus: Hsla = rgb(0x7C5CFA).into();
            let tag: Hsla = rgb(0x10B981).into();
            let att: Hsla = rgb(0xD97706).into();
            Self {
                edge_normal: Hsla::from(rgb(0x9CA3AF)).opacity(0.38),
                edge_dimmed: Hsla::from(rgb(0xB8C0CC)).opacity(0.15),
                edge_highlight: focus.opacity(0.76),
                node_note: rgb(0x555A64).into(),
                node_note_neighbor: rgb(0x454952).into(),
                node_note_dimmed: Hsla::from(rgb(0x555A64)).opacity(0.18),
                node_ghost: rgb(0xC9CFD8).into(),
                node_ghost_neighbor: rgb(0x8E96A4).into(),
                node_ghost_dimmed: Hsla::from(rgb(0xC9CFD8)).opacity(0.30),
                node_tag: tag,
                node_tag_neighbor: rgb(0x059669).into(),
                node_tag_dimmed: tag.opacity(0.20),
                node_attachment: att,
                node_attachment_neighbor: rgb(0xB45309).into(),
                node_attachment_dimmed: att.opacity(0.20),
                node_focus: focus,
                node_focus_halo: focus.opacity(0.16),
                label_note: rgb(0x374151).into(),
                label_ghost: rgb(0x6B7280).into(),
                label_neighbor: rgb(0x1F2937).into(),
                label_focus: rgb(0x111827).into(),
                label_dimmed: Hsla::from(rgb(0x374151)).opacity(0.18),
                current_ring: p.accent,
            }
        }
    }
}

fn parse_hex_hsla(raw: &str) -> Option<Hsla> {
    let hex = raw.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    Some(rgb(val).into())
}

fn spawn_color_group_input(
    initial_query: &str,
    window: &mut Window,
    cx: &mut Context<WeftleafApp>,
) -> ColorGroupInputEntry {
    let query_owned = initial_query.to_string();
    let input = cx.new(|cx| {
        let mut st = InputState::new(window, cx).placeholder("查询 (如 path:notes 或 #标签)");
        if !query_owned.is_empty() {
            st.set_value(query_owned, window, cx);
        }
        st
    });
    let entity_id = input.entity_id();
    let sub = cx.subscribe_in(&input, window, move |view, input_entity, event, _, cx| {
        if let Some(idx) = view
            .graph
            .group_inputs
            .iter()
            .position(|entry| entry.input.entity_id() == entity_id)
            && let Some(group) = view.user_config.graph.color_groups.get_mut(idx)
        {
            match event {
                InputEvent::Change => {
                    group.query = input_entity.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    group.query = input_entity.read(cx).value().to_string();
                    view.persist_user_config(cx);
                    cx.notify();
                }
                _ => {}
            }
        }
    });
    ColorGroupInputEntry { input, _sub: sub }
}

impl WeftleafApp {
    /// Synchronizes graph sliders, color-group inputs, and simulation physics parameters
    /// from `self.user_config.graph` (called after startup config load or settings reset).
    pub(crate) fn sync_graph_controls_from_config(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cfg = self.user_config.graph.clone();
        self.graph
            .slider_text_opacity
            .update(cx, |s, cx| s.set_value(cfg.text_opacity, window, cx));
        self.graph
            .slider_node_size
            .update(cx, |s, cx| s.set_value(cfg.node_size, window, cx));
        self.graph
            .slider_link_thickness
            .update(cx, |s, cx| s.set_value(cfg.link_thickness, window, cx));
        self.graph
            .slider_center_force
            .update(cx, |s, cx| s.set_value(cfg.center_force, window, cx));
        self.graph
            .slider_repel_force
            .update(cx, |s, cx| s.set_value(cfg.repel_force, window, cx));
        self.graph
            .slider_link_force
            .update(cx, |s, cx| s.set_value(cfg.link_force, window, cx));
        self.graph
            .slider_link_distance
            .update(cx, |s, cx| s.set_value(cfg.link_distance, window, cx));

        self.graph.group_inputs = cfg
            .color_groups
            .iter()
            .map(|g| spawn_color_group_input(&g.query, window, cx))
            .collect();
        self.graph.active_color_picker = None;
        self.graph.sim.apply_settings(&cfg);
        self.reapply_graph_filter(true, window, cx);
    }

    pub(crate) fn reset_graph_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.user_config.graph = GraphSettings::default();
        self.graph
            .search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.sync_graph_controls_from_config(window, cx);
        let (vw, vh) = self.graph.viewport_size();
        self.graph
            .sim
            .camera
            .fit_nodes(&self.graph.sim.nodes, vw, vh);
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn reapply_graph_filter(
        &mut self,
        preserve_positions: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(raw) = self.graph.raw_graph.clone() else {
            return;
        };
        let query = self.graph.search_input.read(cx).value().to_string();
        let filter = GraphFilterOptions::from_settings(&self.user_config.graph, query);
        self.graph.interaction.reset();
        self.graph.sim.apply_settings(&self.user_config.graph);
        let was_empty = self.graph.sim.nodes.is_empty();
        self.graph
            .sim
            .apply_graph_snapshot(&raw, &filter, preserve_positions && !was_empty);
        let (vw, vh) = self.graph.viewport_size();
        self.graph.sim.fit_if_needed(vw, vh);
        self.schedule_graph_frame_if_needed(window, cx);
        cx.notify();
    }

    fn add_graph_color_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.user_config.graph.color_groups.len() >= GRAPH_MAX_COLOR_GROUPS {
            return;
        }
        let next_idx = self.user_config.graph.color_groups.len() % COLOR_GROUP_SWATCHES.len();
        let color = COLOR_GROUP_SWATCHES[next_idx].0.to_string();
        self.user_config.graph.color_groups.push(GraphColorGroup {
            query: String::new(),
            color,
        });
        let entry = spawn_color_group_input("", window, cx);
        let focus_target = entry.input.clone();
        self.graph.group_inputs.push(entry);
        focus_target.update(cx, |input, cx| input.focus(window, cx));
        self.persist_user_config(cx);
        cx.notify();
    }

    fn remove_graph_color_group(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.user_config.graph.color_groups.len() {
            self.user_config.graph.color_groups.remove(idx);
        }
        if idx < self.graph.group_inputs.len() {
            self.graph.group_inputs.remove(idx);
        }
        self.graph.active_color_picker = match self.graph.active_color_picker {
            Some(active) if active == idx => None,
            Some(active) if active > idx => Some(active - 1),
            other => other,
        };
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn open_graph_view(
        &mut self,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.is_none() {
            return;
        }
        // When invoked as a workspace action (`record_history == true`), reuse an existing
        // Graph tab or open a dedicated Graph tab (reusing an active Empty tab if present)
        // so open note tabs stay intact in the tab strip.
        if record_history {
            if let Some(existing_graph) = self.tabs.find_graph() {
                if self.tabs.active_id() != Some(existing_graph) {
                    self.request_switch_tab(existing_graph, window, cx);
                } else {
                    self.active_overlay = None;
                    self.schedule_graph_frame_if_needed(window, cx);
                    self.restore_focus(window, cx);
                    cx.notify();
                }
                return;
            }
            let reuse_empty = self.tabs.active().is_some_and(|t| t.target.is_empty());
            if !reuse_empty {
                if self
                    .session
                    .as_ref()
                    .is_some_and(crate::view_models::EditorSession::needs_flush)
                {
                    self.flush_or_confirm_navigation(
                        crate::view_models::PendingNavigation::OpenGraph,
                        window,
                        cx,
                    );
                    return;
                }
                self.dismiss_inline_block_edit();
                self.stash_active_tab();
                self.tabs.open_new_tab(
                    crate::tabs::TabTarget::Graph,
                    self.view_mode,
                    self.mermaid_preview_mode,
                    true,
                );
                self.active_overlay = None;
                self.load_active_tab_into_workspace(window, cx);
                return;
            }
        }

        self.dismiss_inline_block_edit();
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.graph_open = true;
        self.session = None;
        self.canvas_session = None;
        self.file_preview = None;
        self.note_metadata = None;
        self.preview_loading = false;
        self.active_overlay = None;
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.target = crate::tabs::TabTarget::Graph;
            tab.session = None;
            tab.canvas_session = None;
            tab.file_preview = None;
            tab.note_metadata = None;
            tab.history = self.history.clone();
        }
        self.scroll_active_tab_into_view();

        let needs_load = self.graph.sim.vault_id != self.vault.as_ref().map(|v| v.vault_id)
            || self.graph.sim.index_generation != self.index_status.as_ref().map(|s| s.generation)
            || (self.graph.raw_graph.is_none() && !self.graph.loading);

        if needs_load {
            self.refresh_vault_graph(true, window, cx);
        } else {
            self.schedule_graph_frame_if_needed(window, cx);
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn toggle_graph_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.graph_open {
            self.graph.interaction.on_mouse_cancel(&mut self.graph.sim);
            if let Some(prev_id) = self.tabs.last_non_graph_id() {
                self.switch_to_tab_now(prev_id, window, cx);
            } else if let Some(other_id) = self
                .tabs
                .tabs()
                .iter()
                .find(|t| !t.target.is_graph())
                .map(|t| t.id)
            {
                self.switch_to_tab_now(other_id, window, cx);
            } else if let Some(active_id) = self.tabs.active_id()
                && !self.tabs.active().is_some_and(|t| t.pinned)
            {
                self.close_tab_now(active_id, window, cx);
            }
        } else {
            self.open_graph_view(true, window, cx);
        }
    }

    pub(crate) fn refresh_vault_graph(
        &mut self,
        preserve_positions: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.graph.latest_seq = self.graph.latest_seq.saturating_add(1);
        let seq = self.graph.latest_seq;
        self.graph.loading = true;
        self.graph.error = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            // Always fetch the full graph snapshot (including unresolved targets) so
            // client-side filters (`仅显示已创建的笔记`, `孤立文件`, `标签`, `附件`, search)
            // toggle instantaneously without extra IPC roundtrips.
            let mut last_res = client
                .get_vault_graph(VaultGraphRequest {
                    vault_id,
                    include_unresolved: true,
                    max_nodes: None,
                })
                .await;

            // On a cold vault startup, daemon indexing may still be in flight for a few hundred ms;
            // retry briefly while indexing so the graph appears immediately without flashing empty.
            for _ in 0..16 {
                let should_retry = matches!(
                    &last_res,
                    Ok(g) if g.nodes.is_empty()
                        && matches!(g.index_state, IndexState::Indexing | IndexState::Stale)
                );
                if !should_retry {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                last_res = client
                    .get_vault_graph(VaultGraphRequest {
                        vault_id,
                        include_unresolved: true,
                        max_nodes: None,
                    })
                    .await;
            }

            let res = last_res;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.graph.latest_seq
                    || view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id)
                {
                    return;
                }
                view.graph.loading = false;
                match res {
                    Ok(graph) => {
                        view.graph.error = None;
                        view.graph.raw_graph = Some(graph);
                        view.reapply_graph_filter(preserve_positions, window, cx);
                    }
                    Err(err) => {
                        view.graph.error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._graph_task = Some(task);
    }

    pub(crate) fn schedule_graph_frame_if_needed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.graph_open || self.graph.frame_scheduled {
            return;
        }
        if !self.graph.sim.is_active() && !self.graph.sim.needs_initial_fit {
            return;
        }
        self.graph.frame_scheduled = true;
        cx.on_next_frame(window, |view, window, cx| {
            view.tick_graph_simulation(window, cx);
        });
    }

    fn tick_graph_simulation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.graph.frame_scheduled = false;
        if !self.graph_open {
            return;
        }
        let (vw, vh) = self.graph.viewport_size();
        self.graph.sim.fit_if_needed(vw, vh);
        let still_active = self.graph.sim.step();
        cx.notify();
        if still_active || self.graph.sim.needs_initial_fit {
            self.schedule_graph_frame_if_needed(window, cx);
        }
    }

    fn handle_graph_node_click(
        &mut self,
        node_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.graph.sim.nodes.get(node_idx).cloned() else {
            return;
        };

        match node.kind {
            SimNodeKind::Note => {
                let Some(rel_path) = node.relative_path else {
                    return;
                };
                if self.tabs.active().is_some_and(|t| t.pinned) {
                    if let Some(existing) = self.tabs.find_by_path(&rel_path) {
                        self.request_switch_tab(existing, window, cx);
                    } else {
                        self.request_open_path_in_new_tab(rel_path, None, true, window, cx);
                    }
                    return;
                }
                self.history.push_visit(NavTarget::Graph);
                self.graph_open = false;
                self.graph.interaction.reset();

                let already_open = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.relative_path.eq_ignore_ascii_case(&rel_path));
                if already_open {
                    self.restore_focus(window, cx);
                    cx.notify();
                } else {
                    self.request_open_document_at_line(rel_path, None, false, window, cx);
                }
            }
            SimNodeKind::Unresolved => {
                let suggested = node
                    .relative_path
                    .unwrap_or_else(|| format!("{}.md", node.label));
                self.active_overlay = Some(ActiveOverlay::UnresolvedLink {
                    raw_target: node.label,
                    suggested_path: suggested,
                });
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            SimNodeKind::Tag => {
                let tag = node.label.trim_start_matches('#').to_string();
                if !tag.is_empty() {
                    self.open_search_with_tag(tag, window, cx);
                }
            }
            SimNodeKind::Attachment => {
                if let Some(rel_path) = node.relative_path {
                    if self.tabs.active().is_some_and(|t| t.pinned) {
                        if let Some(existing) = self.tabs.find_by_path(&rel_path) {
                            self.request_switch_tab(existing, window, cx);
                        } else {
                            self.request_open_path_in_new_tab(rel_path, None, true, window, cx);
                        }
                        return;
                    }
                    self.history.push_visit(NavTarget::Graph);
                    self.graph_open = false;
                    self.graph.interaction.reset();
                    self.open_file_preview_now(rel_path, false, window, cx);
                }
            }
        }
    }

    pub(crate) fn render_graph_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = self.palette;

        // If layout bounds were already measured on a prior frame, ensure initial fit runs
        // before snapshotting draw coordinates.
        let (measured_w, measured_h) = self.graph.viewport_size();
        self.graph.sim.fit_if_needed(measured_w, measured_h);
        self.schedule_graph_frame_if_needed(window, cx);

        let is_indexing = self
            .index_status
            .as_ref()
            .is_some_and(|st| matches!(st.state, IndexState::Indexing));

        let focus_idx = self.graph.interaction.active_focus_node();
        let hover_footer = match focus_idx.and_then(|i| self.graph.sim.nodes.get(i)) {
            Some(node) => {
                let display_title = match node.title.as_deref() {
                    Some(t) if !t.is_empty() && t != node.label => {
                        format!("{} · {t}", node.label)
                    }
                    _ => node.label.clone(),
                };
                let subtitle = match node.kind {
                    SimNodeKind::Note => {
                        let path = node.relative_path.as_deref().unwrap_or(&node.label);
                        format!("{path} · {} 条关联 · 单击打开", node.degree)
                    }
                    SimNodeKind::Unresolved => {
                        format!("未创建笔记 · 被 {} 篇引用 · 单击新建", node.degree)
                    }
                    SimNodeKind::Tag => {
                        format!("标签节点 · {} 篇笔记使用 · 单击搜索", node.degree)
                    }
                    SimNodeKind::Attachment => {
                        let path = node.relative_path.as_deref().unwrap_or(&node.label);
                        format!("附件 · {path} · {} 处引用 · 单击预览", node.degree)
                    }
                };
                (Some(display_title), subtitle, true)
            }
            None => (
                None,
                "拖拽节点调整布局 · 拖动画布平移 · 滚轮缩放 · 单击节点打开笔记".to_string(),
                false,
            ),
        };

        let active_source_id: Option<SourceId> = self.session.as_ref().map(|s| s.source_id);
        let draw_data = build_draw_data(
            &self.graph.sim,
            &self.user_config.graph,
            focus_idx,
            active_source_id,
            p,
        );

        let bounds_cell = self.graph.canvas_bounds.clone();
        let cursor =
            if self.graph.interaction.is_dragging_node() || self.graph.interaction.is_panning() {
                CursorStyle::ClosedHand
            } else if self.graph.interaction.hovered_node.is_some() {
                CursorStyle::PointingHand
            } else {
                CursorStyle::OpenHand
            };

        let raw_has_nodes = self
            .graph
            .raw_graph
            .as_ref()
            .is_some_and(|g| !g.nodes.is_empty());

        let main_layer: AnyElement = if let Some(err) = &self.graph.error {
            div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    sized_icon(WeftleafIcon::TriangleAlert, icon_size::HERO_EMPTY)
                        .text_color(p.status_err),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child("关系图谱加载失败"),
                )
                .child(
                    div()
                        .max_w(px(620.0))
                        .px(px(24.0))
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .child(err.message.clone()),
                )
                .child(
                    labeled_icon_button(
                        "graph-retry-btn",
                        WeftleafIcon::RefreshCw,
                        "重试",
                        icon_size::BUTTON_LABEL,
                        false,
                    )
                    .primary()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.refresh_vault_graph(false, window, cx);
                    })),
                )
                .into_any_element()
        } else if self.graph.sim.nodes.is_empty() {
            div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(sized_icon(WeftleafIcon::Network, icon_size::HERO_EMPTY).text_color(p.icon))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(if self.graph.loading || is_indexing {
                            "正在索引并构建笔记关系图谱…"
                        } else if raw_has_nodes {
                            "当前筛选条件下没有匹配的图谱节点"
                        } else {
                            "当前目录尚无已索引的笔记节点"
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .child(if raw_has_nodes {
                            "可在右侧图谱设置中调整筛选条件或重置设置"
                        } else {
                            "在笔记中使用 [[双向链接]] 或相对链接后，图谱会自动呈现知识关联"
                        }),
                )
                .when(!self.graph.loading, |el| {
                    if raw_has_nodes {
                        el.child(
                            labeled_icon_button(
                                "graph-empty-reset-filter",
                                WeftleafIcon::RotateCw,
                                "重置图谱筛选",
                                icon_size::BUTTON_LABEL,
                                false,
                            )
                            .ghost()
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.reset_graph_settings(window, cx);
                                },
                            )),
                        )
                    } else {
                        el.child(
                            labeled_icon_button(
                                "graph-empty-scan",
                                WeftleafIcon::RefreshCw,
                                "立即扫描并刷新",
                                icon_size::BUTTON_LABEL,
                                false,
                            )
                            .ghost()
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.trigger_active_vault_scan(window, cx);
                                    view.refresh_vault_graph(false, window, cx);
                                },
                            )),
                        )
                    }
                })
                .into_any_element()
        } else {
            div()
                .id("graph-canvas-surface")
                .relative()
                .size_full()
                .overflow_hidden()
                .bg(p.panel_bg)
                .cursor(cursor)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, event: &MouseDownEvent, window, cx| {
                        let (sx, sy) = view.graph.local_coords(event.position);
                        let (vw, vh) = view.graph.viewport_size();
                        if view
                            .graph
                            .interaction
                            .on_mouse_down(&mut view.graph.sim, sx, sy, vw, vh)
                        {
                            view.schedule_graph_frame_if_needed(window, cx);
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, window, cx| {
                    let (sx, sy) = view.graph.local_coords(event.position);
                    let (vw, vh) = view.graph.viewport_size();
                    if view
                        .graph
                        .interaction
                        .on_mouse_move(&mut view.graph.sim, sx, sy, vw, vh)
                    {
                        view.schedule_graph_frame_if_needed(window, cx);
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|view, event: &MouseUpEvent, window, cx| {
                        let (sx, sy) = view.graph.local_coords(event.position);
                        let (vw, vh) = view.graph.viewport_size();
                        match view.graph.interaction.on_mouse_up(
                            &mut view.graph.sim,
                            sx,
                            sy,
                            vw,
                            vh,
                        ) {
                            PointerAction::OpenNode(idx) => {
                                view.handle_graph_node_click(idx, window, cx);
                            }
                            PointerAction::Changed => {
                                view.schedule_graph_frame_if_needed(window, cx);
                                cx.notify();
                            }
                            PointerAction::None => {}
                        }
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|view, _: &MouseUpEvent, window, cx| {
                        if view.graph.interaction.on_mouse_cancel(&mut view.graph.sim) {
                            view.schedule_graph_frame_if_needed(window, cx);
                            cx.notify();
                        }
                    }),
                )
                .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                    if !*hovered
                        && !view.graph.interaction.is_dragging_node()
                        && !view.graph.interaction.is_panning()
                        && view.graph.interaction.hovered_node.take().is_some()
                    {
                        cx.notify();
                    }
                }))
                .on_scroll(cx.listener(|view, event: &ScrollEvent, _, cx| {
                    let factor = match event.delta {
                        ScrollDelta::Lines(delta) => 1.12_f32.powf(delta.y),
                        ScrollDelta::Pixels(delta) => {
                            let dy: f32 = delta.y.into();
                            (1.0 + dy * 0.0025).clamp(0.75, 1.35)
                        }
                    };
                    let (sx, sy) = view.graph.local_coords(event.position);
                    let (vw, vh) = view.graph.viewport_size();
                    view.graph
                        .sim
                        .camera
                        .zoom_at_screen_point(factor, sx, sy, vw, vh);
                    cx.notify();
                }))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_cell.set(bounds);
                        },
                        move |bounds, _, window, cx| {
                            paint_graph_canvas(bounds, &draw_data, window, cx);
                        },
                    )
                    .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(12.0))
                        .right(px(12.0))
                        .bottom(px(12.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .overflow_hidden()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(radius::MD)
                                .bg(p.surface.opacity(0.92))
                                .shadow(elevation::hovering(&p))
                                .border_1()
                                .border_color(if hover_footer.2 {
                                    p.accent
                                } else {
                                    p.border_subtle
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .when_some(hover_footer.0, |el, title| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .max_w(px(240.0))
                                            .truncate()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(title),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .text_color(p.text_secondary)
                                        .child(hover_footer.1),
                                ),
                        )
                        .when(self.graph.sim.truncated, |el| {
                            el.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(radius::MD)
                                    .bg(p.status_warn_bg)
                                    .border_1()
                                    .border_color(p.status_warn_border)
                                    .text_size(px(11.0))
                                    .text_color(p.status_warn)
                                    .child(format!(
                                        "已截断展示前 {} / {} 个节点",
                                        self.graph.sim.nodes.len(),
                                        self.graph.sim.total_notes
                                    )),
                            )
                        }),
                )
                .into_any_element()
        };

        let right_controls: Option<AnyElement> = if self.graph.error.is_none() {
            Some(self.render_graph_right_settings(p, cx))
        } else {
            None
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(p.panel_bg)
            .child(main_layer)
            .when_some(right_controls, |el, panel| el.child(panel))
    }

    fn render_graph_right_settings(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.graph.settings_open {
            return div()
                .id("graph-settings-fab-wrap")
                .absolute()
                .top(px(12.0))
                .right(px(12.0))
                .rounded(radius::MD)
                .bg(p.surface.opacity(0.94))
                .border_1()
                .border_color(p.border_subtle)
                .shadow(elevation::hovering(&p))
                .p(px(2.0))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(
                    compact_icon_button(
                        "graph-open-settings-btn",
                        WeftleafIcon::Settings,
                        "图谱设置",
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.graph.settings_open = true;
                        cx.notify();
                    })),
                )
                .into_any_element();
        }

        let cfg = &self.user_config.graph;

        // ── Section 1: 筛选 ──
        let filters_header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(8.0))
            .child(
                div()
                    .id("graph-sec-filters-toggle")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.graph.sec_filters_open = !view.graph.sec_filters_open;
                        cx.notify();
                    }))
                    .child(
                        sized_icon(
                            if self.graph.sec_filters_open {
                                WeftleafIcon::ChevronDown
                            } else {
                                WeftleafIcon::ChevronRight
                            },
                            15.0,
                        )
                        .text_color(p.icon),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("筛选"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        compact_icon_button(
                            "graph-settings-reset-btn",
                            WeftleafIcon::RotateCw,
                            "恢复默认图谱设置",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.reset_graph_settings(window, cx);
                        })),
                    )
                    .child(
                        compact_icon_button(
                            "graph-settings-close-btn",
                            WeftleafIcon::Close,
                            "关闭图谱设置",
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.graph.settings_open = false;
                            view.graph.active_color_picker = None;
                            cx.notify();
                        })),
                    ),
            );

        let filters_body = self.graph.sec_filters_open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .px(px(12.0))
                .pb(px(12.0))
                .child(
                    Input::new(&self.graph.search_input)
                        .small()
                        .cleanable(true)
                        .prefix(sized_icon(WeftleafIcon::Search, 15.0).text_color(p.icon)),
                )
                .child(graph_toggle_row(
                    "graph-filter-tags",
                    "标签",
                    cfg.show_tags,
                    p,
                    cx.listener(|view, checked: &bool, window, cx| {
                        view.user_config.graph.show_tags = *checked;
                        view.reapply_graph_filter(true, window, cx);
                        view.persist_user_config(cx);
                    }),
                ))
                .child(graph_toggle_row(
                    "graph-filter-attachments",
                    "附件",
                    cfg.show_attachments,
                    p,
                    cx.listener(|view, checked: &bool, window, cx| {
                        view.user_config.graph.show_attachments = *checked;
                        view.reapply_graph_filter(true, window, cx);
                        view.persist_user_config(cx);
                    }),
                ))
                .child(graph_toggle_row(
                    "graph-filter-existing-only",
                    "仅显示已创建的笔记",
                    cfg.existing_only,
                    p,
                    cx.listener(|view, checked: &bool, window, cx| {
                        view.user_config.graph.existing_only = *checked;
                        view.reapply_graph_filter(true, window, cx);
                        view.persist_user_config(cx);
                    }),
                ))
                .child(graph_toggle_row(
                    "graph-filter-orphans",
                    "孤立文件",
                    cfg.show_orphans,
                    p,
                    cx.listener(|view, checked: &bool, window, cx| {
                        view.user_config.graph.show_orphans = *checked;
                        view.reapply_graph_filter(true, window, cx);
                        view.persist_user_config(cx);
                    }),
                ))
        });

        // ── Section 2: 颜色组 ──
        let groups_header = graph_section_header(
            "graph-sec-groups-toggle",
            "颜色组",
            self.graph.sec_groups_open,
            p,
            cx.listener(|view, _, _, cx| {
                view.graph.sec_groups_open = !view.graph.sec_groups_open;
                cx.notify();
            }),
        );

        let groups_body = self.graph.sec_groups_open.then(|| {
            let mut list = div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(12.0))
                .pb(px(12.0));

            for (idx, group) in cfg.color_groups.iter().enumerate() {
                let Some(entry) = self.graph.group_inputs.get(idx) else {
                    continue;
                };
                let swatch_color = parse_hex_hsla(&group.color).unwrap_or(p.accent);
                let picker_open = self.graph.active_color_picker == Some(idx);

                let row = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&entry.input).small()),
                            )
                            .child(
                                div()
                                    .id(("graph-group-swatch", idx))
                                    .flex_none()
                                    .size(px(20.0))
                                    .rounded_full()
                                    .bg(swatch_color)
                                    .border_2()
                                    .border_color(if picker_open {
                                        p.text_primary
                                    } else {
                                        p.surface
                                    })
                                    .shadow(elevation::thumb(&p))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.graph.active_color_picker =
                                            if view.graph.active_color_picker == Some(idx) {
                                                None
                                            } else {
                                                Some(idx)
                                            };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                compact_icon_button(
                                    ("graph-group-del", idx),
                                    WeftleafIcon::Close,
                                    "删除颜色组",
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.remove_graph_color_group(idx, cx);
                                    },
                                )),
                            ),
                    )
                    .when(picker_open, |el| {
                        let mut palette_row = div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .p(px(6.0))
                            .rounded(radius::SM)
                            .bg(p.sidebar_bg)
                            .border_1()
                            .border_color(p.border_subtle);
                        for (sw_idx, &(hex, _name)) in COLOR_GROUP_SWATCHES.iter().enumerate() {
                            let col = parse_hex_hsla(hex).unwrap_or(p.accent);
                            let selected = group.color.eq_ignore_ascii_case(hex);
                            palette_row = palette_row.child(
                                div()
                                    .id(("graph-swatch-opt", idx * 32 + sw_idx))
                                    .size(px(16.0))
                                    .rounded_full()
                                    .bg(col)
                                    .border_2()
                                    .border_color(if selected {
                                        p.text_primary
                                    } else {
                                        transparent_black()
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(g) =
                                            view.user_config.graph.color_groups.get_mut(idx)
                                        {
                                            g.color = hex.to_string();
                                        }
                                        view.graph.active_color_picker = None;
                                        view.persist_user_config(cx);
                                        cx.notify();
                                    })),
                            );
                        }
                        el.child(palette_row)
                    });

                list = list.child(row);
            }

            list.child(
                Button::new("graph-add-color-group")
                    .outline()
                    .small()
                    .w_full()
                    .label("新建颜色组")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.add_graph_color_group(window, cx);
                    })),
            )
        });

        // ── Section 3: 外观 ──
        let display_header = graph_section_header(
            "graph-sec-display-toggle",
            "外观",
            self.graph.sec_display_open,
            p,
            cx.listener(|view, _, _, cx| {
                view.graph.sec_display_open = !view.graph.sec_display_open;
                cx.notify();
            }),
        );

        let display_body = self.graph.sec_display_open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .px(px(12.0))
                .pb(px(12.0))
                .child(graph_toggle_row(
                    "graph-display-arrows",
                    "箭头",
                    cfg.show_arrows,
                    p,
                    cx.listener(|view, checked: &bool, _, cx| {
                        view.user_config.graph.show_arrows = *checked;
                        view.persist_user_config(cx);
                        cx.notify();
                    }),
                ))
                .child(graph_slider_row(
                    "文本透明度",
                    format!("{:.2}", cfg.text_opacity),
                    &self.graph.slider_text_opacity,
                    p,
                ))
                .child(graph_slider_row(
                    "节点大小",
                    format!("{:.2}", cfg.node_size),
                    &self.graph.slider_node_size,
                    p,
                ))
                .child(graph_slider_row(
                    "连线粗细",
                    format!("{:.2}", cfg.link_thickness),
                    &self.graph.slider_link_thickness,
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(6.0))
                        .pt(px(2.0))
                        .child(
                            Button::new("graph-fit-view-btn")
                                .ghost()
                                .small()
                                .label("适配画布")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    let (vw, vh) = view.graph.viewport_size();
                                    view.graph
                                        .sim
                                        .camera
                                        .fit_nodes(&view.graph.sim.nodes, vw, vh);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("graph-play-animation-btn")
                                .outline()
                                .small()
                                .label("播放动画")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let (vw, vh) = view.graph.viewport_size();
                                    view.graph.sim.animate_layout(vw, vh);
                                    view.schedule_graph_frame_if_needed(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
        });

        // ── Section 4: 力度 ──
        let forces_header = graph_section_header(
            "graph-sec-forces-toggle",
            "力度",
            self.graph.sec_forces_open,
            p,
            cx.listener(|view, _, _, cx| {
                view.graph.sec_forces_open = !view.graph.sec_forces_open;
                cx.notify();
            }),
        );

        let forces_body = self.graph.sec_forces_open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .px(px(12.0))
                .pb(px(12.0))
                .child(graph_slider_row(
                    "图谱向心力",
                    format!("{:.2}", cfg.center_force),
                    &self.graph.slider_center_force,
                    p,
                ))
                .child(graph_slider_row(
                    "节点间的排斥力",
                    format!("{:.2}", cfg.repel_force),
                    &self.graph.slider_repel_force,
                    p,
                ))
                .child(graph_slider_row(
                    "相连节点间的吸引力",
                    format!("{:.2}", cfg.link_force),
                    &self.graph.slider_link_force,
                    p,
                ))
                .child(graph_slider_row(
                    "连线长度",
                    format!("{:.0}", cfg.link_distance),
                    &self.graph.slider_link_distance,
                    p,
                ))
        });

        let (_, vh) = self.graph.viewport_size();
        let max_panel_h = if vh > 48.0 {
            (vh - 24.0).max(220.0)
        } else {
            640.0
        };

        div()
            .id("graph-settings-card")
            .absolute()
            .top(px(12.0))
            .right(px(12.0))
            .w(px(276.0))
            .max_h(px(max_panel_h))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .rounded(radius::LG)
            .bg(p.surface.opacity(0.96))
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(filters_header)
            .when_some(filters_body, |el, body| el.child(body))
            .child(div().w_full().h(px(1.0)).flex_none().bg(p.border_subtle))
            .child(groups_header)
            .when_some(groups_body, |el, body| el.child(body))
            .child(div().w_full().h(px(1.0)).flex_none().bg(p.border_subtle))
            .child(display_header)
            .when_some(display_body, |el, body| el.child(body))
            .child(div().w_full().h(px(1.0)).flex_none().bg(p.border_subtle))
            .child(forces_header)
            .when_some(forces_body, |el, body| el.child(body))
            .into_any_element()
    }
}

fn graph_section_header(
    id: &'static str,
    title: &'static str,
    open: bool,
    p: WeftleafPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(9.0))
        .cursor_pointer()
        .on_click(on_click)
        .child(
            sized_icon(
                if open {
                    WeftleafIcon::ChevronDown
                } else {
                    WeftleafIcon::ChevronRight
                },
                15.0,
            )
            .text_color(p.icon),
        )
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_primary)
                .child(title),
        )
}

fn graph_toggle_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    p: WeftleafPalette,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(p.text_primary)
                .child(label),
        )
        .child(
            Switch::new(id)
                .small()
                .checked(checked)
                .color(p.accent)
                .accessibility_label(label)
                .on_change(on_change),
        )
}

fn graph_slider_row(
    label: &'static str,
    value_text: String,
    state: &Entity<SliderState>,
    p: WeftleafPalette,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(p.text_primary)
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(38.0))
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .child(value_text),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Slider::new(state)
                            .horizontal()
                            .bg(p.accent)
                            .accessibility_label(label),
                    ),
                ),
        )
}

fn build_draw_data(
    sim: &GraphSimulation,
    settings: &GraphSettings,
    focus_idx: Option<usize>,
    active_source_id: Option<SourceId>,
    palette: WeftleafPalette,
) -> GraphDrawData {
    let parsed_groups: Vec<(&str, Hsla)> = settings
        .color_groups
        .iter()
        .filter_map(|g| {
            let q = g.query.trim();
            if q.is_empty() {
                return None;
            }
            Some((q, parse_hex_hsla(&g.color)?))
        })
        .collect();

    let nodes: Vec<DrawNode> = sim
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| {
            let is_focus = focus_idx == Some(idx);
            let is_neighbor = focus_idx.is_some_and(|f| f != idx && sim.is_neighbor(f, idx));
            let is_current_doc = active_source_id.is_some() && node.source_id == active_source_id;
            let custom_color = parsed_groups
                .iter()
                .find(|(q, _)| matches_graph_query(node, q))
                .map(|(_, col)| *col);
            DrawNode {
                wx: node.x,
                wy: node.y,
                world_radius: node.radius,
                label: SharedString::from(node.label.clone()),
                kind: node.kind,
                custom_color,
                is_focus,
                is_neighbor,
                is_current_doc,
                degree: node.degree,
            }
        })
        .collect();

    let edges: Vec<DrawEdge> = sim
        .edges
        .iter()
        .map(|e| {
            let highlighted = focus_idx.is_some_and(|f| e.a == f || e.b == f);
            DrawEdge {
                a: e.a,
                b: e.b,
                bidirectional: e.bidirectional,
                highlighted,
            }
        })
        .collect();

    GraphDrawData {
        palette,
        camera: sim.camera,
        needs_initial_fit: sim.needs_initial_fit,
        has_focus: focus_idx.is_some(),
        show_arrows: settings.show_arrows,
        text_opacity: settings.text_opacity,
        node_size: settings.node_size,
        link_thickness: settings.link_thickness,
        nodes,
        edges,
    }
}

fn push_arrowhead(
    builder: &mut PathBuilder,
    tip_x: f32,
    tip_y: f32,
    ux: f32,
    uy: f32,
    len: f32,
    half_w: f32,
) {
    let base_x = tip_x - ux * len;
    let base_y = tip_y - uy * len;
    let px_perp = -uy * half_w;
    let py_perp = ux * half_w;
    builder.move_to(point(px(tip_x), px(tip_y)));
    builder.line_to(point(px(base_x + px_perp), px(base_y + py_perp)));
    builder.line_to(point(px(base_x - px_perp), px(base_y - py_perp)));
    builder.close();
}

fn paint_graph_canvas(
    bounds: Bounds<Pixels>,
    data: &GraphDrawData,
    window: &mut Window,
    cx: &mut App,
) {
    let vw: f32 = bounds.size.width.into();
    let vh: f32 = bounds.size.height.into();
    if vw <= 1.0 || vh <= 1.0 || data.nodes.is_empty() {
        return;
    }

    let mut cam = data.camera;
    if data.needs_initial_fit {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for n in &data.nodes {
            min_x = min_x.min(n.wx - n.world_radius);
            max_x = max_x.max(n.wx + n.world_radius);
            min_y = min_y.min(n.wy - n.world_radius);
            max_y = max_y.max(n.wy + n.world_radius);
        }
        cam.center_x = (min_x + max_x) * 0.5;
        cam.center_y = (min_y + max_y) * 0.5;
        let span_x = (max_x - min_x).max(160.0);
        let span_y = (max_y - min_y).max(140.0);
        let pad_x = (vw * 0.14).clamp(72.0, 150.0);
        let pad_y = (vh * 0.14).clamp(64.0, 130.0);
        let avail_w = (vw - pad_x * 2.0).max(80.0);
        let avail_h = (vh - pad_y * 2.0).max(80.0);
        cam.zoom = (avail_w / span_x).min(avail_h / span_y).clamp(0.15, 1.05);
    }

    let colors = GraphColors::for_palette(data.palette);
    let ox: f32 = bounds.origin.x.into();
    let oy: f32 = bounds.origin.y.into();

    let screen_pos: Vec<(f32, f32, f32)> = data
        .nodes
        .iter()
        .map(|n| {
            let (sx, sy) = cam.world_to_screen(n.wx, n.wy, vw, vh);
            let r = (n.world_radius * data.node_size * cam.zoom).clamp(2.4, 42.0);
            (sx, sy, r)
        })
        .collect();

    let margin = 180.0_f32;
    let is_visible_pt =
        |sx: f32, sy: f32| sx >= -margin && sx <= vw + margin && sy >= -margin && sy <= vh + margin;

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. Batched background edges (normal or spotlight-dimmed) and optional arrowheads.
        let base_edge_width = px((if data.has_focus { 0.9 } else { 1.0 }) * data.link_thickness);
        let base_edge_color = if data.has_focus {
            colors.edge_dimmed
        } else {
            colors.edge_normal
        };
        let mut base_edges = PathBuilder::stroke(base_edge_width);
        let mut has_base_edges = false;

        let mut hi_edges = PathBuilder::stroke(px(1.45 * data.link_thickness));
        let mut has_hi_edges = false;

        let mut base_arrows = PathBuilder::fill();
        let mut has_base_arrows = false;
        let mut hi_arrows = PathBuilder::fill();
        let mut has_hi_arrows = false;

        let arrow_len = (5.5 + data.link_thickness * 1.6).clamp(5.0, 12.0);
        let arrow_half_w = arrow_len * 0.44;

        for edge in &data.edges {
            let (ax, ay, ra) = screen_pos[edge.a];
            let (bx, by, rb) = screen_pos[edge.b];
            if !is_visible_pt(ax, ay) && !is_visible_pt(bx, by) {
                continue;
            }
            let pax = ox + ax;
            let pay = oy + ay;
            let pbx = ox + bx;
            let pby = oy + by;
            let pa = point(px(pax), px(pay));
            let pb = point(px(pbx), px(pby));
            if edge.highlighted {
                hi_edges.move_to(pa);
                hi_edges.line_to(pb);
                has_hi_edges = true;
            } else {
                base_edges.move_to(pa);
                base_edges.line_to(pb);
                has_base_edges = true;
            }

            if data.show_arrows {
                let dx = pbx - pax;
                let dy = pby - pay;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > ra + rb + arrow_len + 3.0 {
                    let ux = dx / dist;
                    let uy = dy / dist;
                    let tip_bx = pbx - ux * (rb + 2.0);
                    let tip_by = pby - uy * (rb + 2.0);
                    if edge.highlighted {
                        push_arrowhead(
                            &mut hi_arrows,
                            tip_bx,
                            tip_by,
                            ux,
                            uy,
                            arrow_len,
                            arrow_half_w,
                        );
                        if edge.bidirectional {
                            let tip_ax = pax + ux * (ra + 2.0);
                            let tip_ay = pay + uy * (ra + 2.0);
                            push_arrowhead(
                                &mut hi_arrows,
                                tip_ax,
                                tip_ay,
                                -ux,
                                -uy,
                                arrow_len,
                                arrow_half_w,
                            );
                        }
                        has_hi_arrows = true;
                    } else {
                        push_arrowhead(
                            &mut base_arrows,
                            tip_bx,
                            tip_by,
                            ux,
                            uy,
                            arrow_len,
                            arrow_half_w,
                        );
                        if edge.bidirectional {
                            let tip_ax = pax + ux * (ra + 2.0);
                            let tip_ay = pay + uy * (ra + 2.0);
                            push_arrowhead(
                                &mut base_arrows,
                                tip_ax,
                                tip_ay,
                                -ux,
                                -uy,
                                arrow_len,
                                arrow_half_w,
                            );
                        }
                        has_base_arrows = true;
                    }
                }
            }
        }

        if has_base_edges && let Ok(path) = base_edges.build() {
            window.paint_path(path, base_edge_color);
        }
        if has_base_arrows && let Ok(path) = base_arrows.build() {
            let arrow_color = base_edge_color.opacity((base_edge_color.a * 1.45).min(0.85));
            window.paint_path(path, arrow_color);
        }
        if has_hi_edges && let Ok(path) = hi_edges.build() {
            window.paint_path(path, colors.edge_highlight);
        }
        if has_hi_arrows && let Ok(path) = hi_arrows.build() {
            window.paint_path(path, colors.edge_highlight);
        }

        // 2. Paint node circles in 3 z-order passes so circles never paint over labels:
        //    Pass 0: dimmed / normal nodes
        //    Pass 1: highlighted neighbor nodes
        //    Pass 2: focused (hovered / dragged) node on top
        let zoom_fade = graph_label_zoom_fade(cam.zoom);

        struct LabelCandidate {
            idx: usize,
            cx_px: f32,
            cy_px: f32,
            r: f32,
            color: Hsla,
        }
        let mut label_candidates: Vec<LabelCandidate> = Vec::new();

        for pass in 0..3u8 {
            for (idx, node) in data.nodes.iter().enumerate() {
                let node_pass = if node.is_focus {
                    2
                } else if node.is_neighbor {
                    1
                } else {
                    0
                };
                if node_pass != pass {
                    continue;
                }

                let (sx, sy, base_r) = screen_pos[idx];
                if !is_visible_pt(sx, sy) {
                    continue;
                }
                let cx_px = ox + sx;
                let cy_px = oy + sy;
                let r = if node.is_focus {
                    (base_r * 1.14).min(48.0)
                } else {
                    base_r
                };

                // Soft spotlight halo behind hovered/dragged node.
                if node.is_focus {
                    let halo_r = r + 4.5;
                    let halo_bounds = Bounds::new(
                        point(px(cx_px - halo_r), px(cy_px - halo_r)),
                        size(px(halo_r * 2.0), px(halo_r * 2.0)),
                    );
                    window.paint_quad(quad(
                        halo_bounds,
                        Corners::all(px(halo_r)),
                        colors.node_focus_halo,
                        Edges::all(px(0.0)),
                        transparent_black(),
                        BorderStyle::Solid,
                    ));
                }

                let fill_color = if node.is_focus {
                    colors.node_focus
                } else if let Some(group_col) = node.custom_color {
                    if data.has_focus && !node.is_neighbor {
                        group_col.opacity(0.20)
                    } else {
                        group_col
                    }
                } else if data.has_focus {
                    if node.is_neighbor {
                        match node.kind {
                            SimNodeKind::Note => colors.node_note_neighbor,
                            SimNodeKind::Unresolved => colors.node_ghost_neighbor,
                            SimNodeKind::Tag => colors.node_tag_neighbor,
                            SimNodeKind::Attachment => colors.node_attachment_neighbor,
                        }
                    } else {
                        match node.kind {
                            SimNodeKind::Note => colors.node_note_dimmed,
                            SimNodeKind::Unresolved => colors.node_ghost_dimmed,
                            SimNodeKind::Tag => colors.node_tag_dimmed,
                            SimNodeKind::Attachment => colors.node_attachment_dimmed,
                        }
                    }
                } else {
                    match node.kind {
                        SimNodeKind::Note => colors.node_note,
                        SimNodeKind::Unresolved => colors.node_ghost,
                        SimNodeKind::Tag => colors.node_tag,
                        SimNodeKind::Attachment => colors.node_attachment,
                    }
                };

                let (border_w, border_color) =
                    if node.is_current_doc && !node.is_focus && !data.has_focus {
                        (1.8, colors.current_ring)
                    } else {
                        (0.0, transparent_black())
                    };

                let circle_bounds = Bounds::new(
                    point(px(cx_px - r), px(cy_px - r)),
                    size(px(r * 2.0), px(r * 2.0)),
                );
                window.paint_quad(quad(
                    circle_bounds,
                    Corners::all(px(r)),
                    fill_color,
                    Edges::all(px(border_w)),
                    border_color,
                    BorderStyle::Solid,
                ));

                if node.label.is_empty() {
                    continue;
                }

                let base_label = if node.is_focus {
                    colors.label_focus
                } else if data.has_focus {
                    if node.is_neighbor {
                        colors.label_neighbor
                    } else {
                        colors.label_dimmed
                    }
                } else {
                    match node.kind {
                        SimNodeKind::Unresolved => colors.label_ghost,
                        SimNodeKind::Note | SimNodeKind::Tag | SimNodeKind::Attachment => {
                            colors.label_note
                        }
                    }
                };
                let alpha = graph_label_alpha(
                    base_label.a,
                    data.text_opacity,
                    zoom_fade,
                    data.has_focus,
                    node.is_focus,
                    node.is_neighbor,
                );
                if alpha < 0.03 {
                    continue;
                }

                let mut label_color = base_label;
                label_color.a = alpha;
                label_candidates.push(LabelCandidate {
                    idx,
                    cx_px,
                    cy_px,
                    r,
                    color: label_color,
                });
            }
        }

        // 3. Paint surviving node labels after circles with priority-ordered screen-space
        //    collision culling so labels fade cleanly when zoomed out and never pile up.
        if !label_candidates.is_empty() {
            let base_text_style = window.text_style();
            let font_px = (11.5 * cam.zoom.sqrt()).clamp(9.5, 13.5);

            label_candidates.sort_by(|a, b| {
                let na = &data.nodes[a.idx];
                let nb = &data.nodes[b.idx];
                nb.is_focus
                    .cmp(&na.is_focus)
                    .then_with(|| nb.is_neighbor.cmp(&na.is_neighbor))
                    .then_with(|| nb.is_current_doc.cmp(&na.is_current_doc))
                    .then_with(|| nb.degree.cmp(&na.degree))
                    .then_with(|| a.idx.cmp(&b.idx))
            });

            let mut placed_rects: Vec<LabelRect> = Vec::with_capacity(label_candidates.len());
            let mut accepted_labels = Vec::with_capacity(label_candidates.len());

            for cand in label_candidates {
                let node = &data.nodes[cand.idx];
                let item_font_px = if node.is_focus {
                    font_px.max(11.0)
                } else {
                    font_px
                };
                let font_size = px(item_font_px);
                let line_height_px = item_font_px * 1.3;
                let line_height = px(line_height_px);

                let font = Font {
                    family: base_text_style.font_family.clone(),
                    features: base_text_style.font_features.clone(),
                    fallbacks: base_text_style.font_fallbacks.clone(),
                    weight: if node.is_focus {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    },
                    style: base_text_style.font_style,
                };
                let run = TextRun {
                    len: node.label.len(),
                    font,
                    color: cand.color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line(node.label.clone(), font_size, &[run], None);
                let top_y = cand.cy_px + cand.r + 4.5;
                let rect = LabelRect::from_centered_label(
                    cand.cx_px,
                    top_y,
                    f32::from(shaped.width),
                    line_height_px,
                    4.0,
                    2.0,
                );
                if !node.is_focus && placed_rects.iter().any(|existing| existing.overlaps(&rect)) {
                    continue;
                }
                placed_rects.push(rect);
                let label_x = px(cand.cx_px) - shaped.width * 0.5;
                accepted_labels.push((shaped, point(label_x, px(top_y)), line_height));
            }

            // Paint lower-priority labels first so the focused label always sits on top.
            for (shaped, origin, line_height) in accepted_labels.into_iter().rev() {
                let _ = shaped.paint(origin, line_height, TextAlign::Left, None, window, cx);
            }
        }
    });
}
