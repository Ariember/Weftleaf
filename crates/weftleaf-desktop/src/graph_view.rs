//! Native GPUI Relationship Graph view (`关系图谱`) with force-directed layout,
//! node dragging, hover spotlight highlighting, zoom/pan, and single-click note opening.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, BorderStyle, Bounds, ContentMask, Context, Corners, CursorStyle, Edges, Font, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, PathBuilder, Pixels, ScrollDelta, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled as _, TextAlign, TextRun, Window, canvas, div, point,
    px, quad, rgb, size, transparent_black,
};
use weftleaf_core::{CoreError, GraphNodeKind, IndexState, SourceId, VaultGraphRequest};

use crate::graph_sim::{GraphCamera, GraphInteraction, GraphSimulation, PointerAction};
use crate::icons::WeftleafIcon;
use crate::theme::WeftleafPalette;
use crate::view_models::{ActiveOverlay, NavTarget};
use crate::views::WeftleafApp;

pub struct GraphViewState {
    pub sim: GraphSimulation,
    pub interaction: GraphInteraction,
    pub canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub include_unresolved: bool,
    pub loading: bool,
    pub frame_scheduled: bool,
    pub error: Option<CoreError>,
    pub latest_seq: u64,
}

impl Default for GraphViewState {
    fn default() -> Self {
        Self {
            sim: GraphSimulation::default(),
            interaction: GraphInteraction::default(),
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            include_unresolved: true,
            loading: false,
            frame_scheduled: false,
            error: None,
            latest_seq: 0,
        }
    }
}

impl GraphViewState {
    pub fn reset_for_vault_switch(&mut self) {
        self.sim.clear();
        self.interaction.reset();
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
    is_unresolved: bool,
    is_focus: bool,
    is_neighbor: bool,
    is_current_doc: bool,
    degree: u32,
}

struct DrawEdge {
    a: usize,
    b: usize,
    highlighted: bool,
}

struct GraphDrawData {
    palette: WeftleafPalette,
    camera: GraphCamera,
    needs_initial_fit: bool,
    has_focus: bool,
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

impl WeftleafApp {
    pub(crate) fn open_graph_view(
        &mut self,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.is_none() {
            self.info_notice = Some("请先打开一个本地 Markdown 目录，再查看关系图谱".to_string());
            cx.notify();
            return;
        }
        if record_history
            && !self.graph_open
            && let Some(prev) = self.active_path().map(str::to_string)
        {
            self.history.push_visit(NavTarget::Note(prev));
        }

        self.graph_open = true;
        self.active_overlay = None;
        self.info_notice = None;

        let needs_load = self.graph.sim.vault_id != self.vault.as_ref().map(|v| v.vault_id)
            || self.graph.sim.index_generation != self.index_status.as_ref().map(|s| s.generation)
            || (self.graph.sim.nodes.is_empty() && !self.graph.loading);

        if needs_load {
            self.refresh_vault_graph(true, window, cx);
        } else {
            self.schedule_graph_frame_if_needed(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_graph_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.graph_open {
            if self.active_path().is_some() {
                self.history.push_visit(NavTarget::Graph);
            }
            self.graph_open = false;
            self.graph.interaction.on_mouse_cancel(&mut self.graph.sim);
            cx.notify();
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
        let include_unresolved = self.graph.include_unresolved;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let mut last_res = client
                .get_vault_graph(VaultGraphRequest {
                    vault_id,
                    include_unresolved,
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
                        include_unresolved,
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
                        view.graph.interaction.reset();
                        let was_empty = view.graph.sim.nodes.is_empty();
                        view.graph
                            .sim
                            .load_graph(graph, preserve_positions && !was_empty);
                        let (vw, vh) = view.graph.viewport_size();
                        view.graph.sim.fit_if_needed(vw, vh);
                        view.schedule_graph_frame_if_needed(window, cx);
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
            GraphNodeKind::Note => {
                let Some(rel_path) = node.relative_path else {
                    return;
                };
                self.history.push_visit(NavTarget::Graph);
                self.graph_open = false;
                self.graph.interaction.reset();

                let already_open = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.relative_path.eq_ignore_ascii_case(&rel_path));
                if already_open {
                    self.editor.focus(window, cx);
                    cx.notify();
                } else {
                    self.request_open_document_at_line(rel_path, None, false, window, cx);
                }
            }
            GraphNodeKind::Unresolved => {
                let suggested = node
                    .relative_path
                    .unwrap_or_else(|| format!("{}.md", node.label));
                self.active_overlay = Some(ActiveOverlay::UnresolvedLink {
                    raw_target: node.label,
                    suggested_path: suggested,
                });
                cx.notify();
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

        let note_count = self
            .graph
            .sim
            .nodes
            .iter()
            .filter(|n| n.kind == GraphNodeKind::Note)
            .count();
        let ghost_count = self.graph.sim.nodes.len().saturating_sub(note_count);
        let edge_count = self.graph.sim.edges.len();
        let zoom_pct = (self.graph.sim.camera.zoom * 100.0).round() as i32;
        let show_ghosts = self.graph.include_unresolved;
        let has_session = self.active_path().is_some();

        let is_indexing = self
            .index_status
            .as_ref()
            .is_some_and(|st| matches!(st.state, IndexState::Indexing));
        let stats_text = if (self.graph.loading || is_indexing) && self.graph.sim.nodes.is_empty() {
            "正在构建图谱…".to_string()
        } else if ghost_count > 0 {
            format!("{note_count} 篇笔记 · {ghost_count} 个未创建 · {edge_count} 条关联")
        } else {
            format!("{note_count} 篇笔记 · {edge_count} 条关联")
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .pb(px(8.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .min_w_0()
                    .child(
                        Icon::new(WeftleafIcon::Network)
                            .small()
                            .text_color(p.accent),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("关系图谱"),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(p.sidebar_bg)
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child(stats_text),
                    )
                    .when(self.graph.sim.truncated, |el| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(p.status_warn_bg)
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
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("graph-toggle-ghosts")
                            .ghost()
                            .small()
                            .selected(show_ghosts)
                            .icon(if show_ghosts {
                                WeftleafIcon::Eye
                            } else {
                                WeftleafIcon::EyeOff
                            })
                            .tooltip(if show_ghosts {
                                "隐藏未创建的链接节点"
                            } else {
                                "显示未创建的链接节点"
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.graph.include_unresolved = !view.graph.include_unresolved;
                                view.refresh_vault_graph(true, window, cx);
                            })),
                    )
                    .child(div().w(px(1.0)).h(px(14.0)).mx(px(4.0)).bg(p.border))
                    .child(
                        Button::new("graph-zoom-out")
                            .ghost()
                            .small()
                            .icon(WeftleafIcon::Minus)
                            .tooltip("缩小图谱")
                            .on_click(cx.listener(|view, _, _, cx| {
                                let (vw, vh) = view.graph.viewport_size();
                                view.graph.sim.camera.zoom_at_screen_point(
                                    1.0 / 1.25,
                                    vw * 0.5,
                                    vh * 0.5,
                                    vw,
                                    vh,
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("graph-zoom-reset")
                            .ghost()
                            .small()
                            .label(format!("{zoom_pct}%"))
                            .tooltip("适配全部节点到画布")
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
                        Button::new("graph-zoom-in")
                            .ghost()
                            .small()
                            .icon(WeftleafIcon::Plus)
                            .tooltip("放大图谱")
                            .on_click(cx.listener(|view, _, _, cx| {
                                let (vw, vh) = view.graph.viewport_size();
                                view.graph.sim.camera.zoom_at_screen_point(
                                    1.25,
                                    vw * 0.5,
                                    vh * 0.5,
                                    vw,
                                    vh,
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("graph-fit-view")
                            .ghost()
                            .small()
                            .icon(WeftleafIcon::Maximize)
                            .tooltip("居中适配视图")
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
                        Button::new("graph-relayout")
                            .ghost()
                            .small()
                            .icon(WeftleafIcon::RefreshCw)
                            .tooltip("重新布局并刷新图谱")
                            .loading(self.graph.loading)
                            .on_click(cx.listener(|view, _, window, cx| {
                                let (vw, vh) = view.graph.viewport_size();
                                view.graph.sim.relayout(vw, vh);
                                view.refresh_vault_graph(false, window, cx);
                            })),
                    )
                    .when(has_session, |el| {
                        el.child(div().w(px(1.0)).h(px(14.0)).mx(px(4.0)).bg(p.border))
                            .child(
                                Button::new("graph-back-to-note")
                                    .ghost()
                                    .small()
                                    .icon(WeftleafIcon::FileText)
                                    .label("返回笔记")
                                    .tooltip("返回当前打开的笔记 (Ctrl+G)")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_graph_view(window, cx);
                                    })),
                            )
                    }),
            );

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
                    GraphNodeKind::Note => {
                        let path = node.relative_path.as_deref().unwrap_or(&node.label);
                        format!("{path} · {} 条关联 · 单击打开", node.degree)
                    }
                    GraphNodeKind::Unresolved => {
                        format!("未创建笔记 · 被 {} 篇引用 · 单击新建", node.degree)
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
        let draw_data = build_draw_data(&self.graph.sim, focus_idx, active_source_id, p);

        let bounds_cell = self.graph.canvas_bounds.clone();
        let cursor =
            if self.graph.interaction.is_dragging_node() || self.graph.interaction.is_panning() {
                CursorStyle::ClosedHand
            } else if self.graph.interaction.hovered_node.is_some() {
                CursorStyle::PointingHand
            } else {
                CursorStyle::OpenHand
            };

        let body = if let Some(err) = &self.graph.error {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    Icon::new(WeftleafIcon::TriangleAlert)
                        .large()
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
                    Button::new("graph-retry-btn")
                        .primary()
                        .small()
                        .icon(WeftleafIcon::RefreshCw)
                        .label("重试")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.refresh_vault_graph(false, window, cx);
                        })),
                )
                .into_any_element()
        } else if self.graph.sim.nodes.is_empty() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    Icon::new(WeftleafIcon::Network)
                        .large()
                        .text_color(p.text_secondary),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(if self.graph.loading || is_indexing {
                            "正在索引并构建笔记关系图谱…"
                        } else {
                            "当前目录尚无已索引的笔记节点"
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .child("在笔记中使用 [[双向链接]] 或相对链接后，图谱会自动呈现知识关联"),
                )
                .when(!self.graph.loading, |el| {
                    el.child(
                        Button::new("graph-empty-scan")
                            .ghost()
                            .small()
                            .icon(WeftleafIcon::RefreshCw)
                            .label("立即扫描并刷新")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.trigger_active_vault_scan(window, cx);
                                view.refresh_vault_graph(false, window, cx);
                            })),
                    )
                })
                .into_any_element()
        } else {
            div()
                .id("graph-canvas-surface")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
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
                        .left(px(10.0))
                        .bottom(px(8.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .bg(p.panel_bg.opacity(0.92))
                        .border_1()
                        .border_color(if hover_footer.2 { p.accent } else { p.border })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .when_some(hover_footer.0, |el, title| {
                            el.child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(title),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.text_secondary)
                                .child(hover_footer.1),
                        ),
                )
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(8.0))
            .child(header)
            .child(body)
    }
}

fn build_draw_data(
    sim: &GraphSimulation,
    focus_idx: Option<usize>,
    active_source_id: Option<SourceId>,
    palette: WeftleafPalette,
) -> GraphDrawData {
    let nodes: Vec<DrawNode> = sim
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| {
            let is_focus = focus_idx == Some(idx);
            let is_neighbor = focus_idx.is_some_and(|f| f != idx && sim.is_neighbor(f, idx));
            let is_current_doc = active_source_id.is_some() && node.source_id == active_source_id;
            DrawNode {
                wx: node.x,
                wy: node.y,
                world_radius: node.radius,
                label: SharedString::from(node.label.clone()),
                is_unresolved: node.kind == GraphNodeKind::Unresolved,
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
                highlighted,
            }
        })
        .collect();

    GraphDrawData {
        palette,
        camera: sim.camera,
        needs_initial_fit: sim.needs_initial_fit,
        has_focus: focus_idx.is_some(),
        nodes,
        edges,
    }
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
            let r = (n.world_radius * cam.zoom).clamp(3.0, 20.0);
            (sx, sy, r)
        })
        .collect();

    let margin = 180.0_f32;
    let is_visible_pt =
        |sx: f32, sy: f32| sx >= -margin && sx <= vw + margin && sy >= -margin && sy <= vh + margin;

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. Batched background edges (normal or spotlight-dimmed).
        let base_edge_width = if data.has_focus { px(0.9) } else { px(1.0) };
        let base_edge_color = if data.has_focus {
            colors.edge_dimmed
        } else {
            colors.edge_normal
        };
        let mut base_edges = PathBuilder::stroke(base_edge_width);
        let mut has_base_edges = false;

        let mut hi_edges = PathBuilder::stroke(px(1.45));
        let mut has_hi_edges = false;

        for edge in &data.edges {
            let (ax, ay, _) = screen_pos[edge.a];
            let (bx, by, _) = screen_pos[edge.b];
            if !is_visible_pt(ax, ay) && !is_visible_pt(bx, by) {
                continue;
            }
            let pa = point(px(ox + ax), px(oy + ay));
            let pb = point(px(ox + bx), px(oy + by));
            if edge.highlighted {
                hi_edges.move_to(pa);
                hi_edges.line_to(pb);
                has_hi_edges = true;
            } else {
                base_edges.move_to(pa);
                base_edges.line_to(pb);
                has_base_edges = true;
            }
        }

        if has_base_edges && let Ok(path) = base_edges.build() {
            window.paint_path(path, base_edge_color);
        }
        if has_hi_edges && let Ok(path) = hi_edges.build() {
            window.paint_path(path, colors.edge_highlight);
        }

        // 2. Paint nodes & labels in 3 z-order passes:
        //    Pass 0: dimmed / normal nodes
        //    Pass 1: highlighted neighbor nodes
        //    Pass 2: focused (hovered / dragged) node on top
        let base_text_style = window.text_style();
        let font_px = (11.5 * cam.zoom.sqrt()).clamp(9.5, 13.5);
        let font_size = px(font_px);
        let line_height = px(font_px * 1.3);
        let large_graph = data.nodes.len() > 80;
        let label_lod_alpha = if large_graph && cam.zoom < 0.55 {
            ((cam.zoom - 0.25) / 0.30).clamp(0.0, 1.0)
        } else {
            1.0
        };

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
                    (base_r * 1.14).min(28.0)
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
                } else if data.has_focus {
                    if node.is_neighbor {
                        if node.is_unresolved {
                            colors.node_ghost_neighbor
                        } else {
                            colors.node_note_neighbor
                        }
                    } else if node.is_unresolved {
                        colors.node_ghost_dimmed
                    } else {
                        colors.node_note_dimmed
                    }
                } else if node.is_unresolved {
                    colors.node_ghost
                } else {
                    colors.node_note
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

                // Draw centered label beneath the node.
                let label_color = if node.is_focus {
                    colors.label_focus
                } else if data.has_focus {
                    if node.is_neighbor {
                        colors.label_neighbor
                    } else {
                        colors.label_dimmed
                    }
                } else {
                    let base = if node.is_unresolved {
                        colors.label_ghost
                    } else {
                        colors.label_note
                    };
                    if large_graph && label_lod_alpha < 0.99 && node.degree < 4 {
                        base.opacity(label_lod_alpha)
                    } else {
                        base
                    }
                };

                if label_color.a < 0.03 || node.label.is_empty() {
                    continue;
                }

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
                    color: label_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line(node.label.clone(), font_size, &[run], None);
                let label_x = px(cx_px) - shaped.width * 0.5;
                let label_y = px(cy_px + r + 4.5);
                let _ = shaped.paint(
                    point(label_x, label_y),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    });
}
