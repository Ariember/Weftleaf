//! Hierarchical document outline model and right-sidebar Outline Preview panel.
//!
//! Renders an Obsidian-inspired collapsible heading tree with vertical indent guides, live active
//! heading highlight, inline heading search/filter, locate-active-heading, and collapse/expand all.
//! Clicking any heading jumps directly to the matching position in Preview, Split, or Source mode.

use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, canvas, div, point, px,
    relative,
};
use weftleaf_core::LinkResolutionStatus;
use weftleaf_markdown::{FrontmatterValue, OutlineHeading};

use crate::icons::{WeftleafIcon, icon_size, sized_icon, toolbar_icon_button};
use crate::theme::{radius, ui_rem};
use crate::ui::{HoverFill, mix};
use crate::view_models::{InspectorTab, ViewMode};
use crate::views::{WeftleafApp, display_note_name};

/// Right sidebar width — wide enough for the 5 inspector tab buttons plus Windows caption controls.
pub(crate) const RIGHT_SIDEBAR_WIDTH: f32 = 304.0;

/// One node in the hierarchical document outline tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineNode {
    /// 0-based index into [`weftleaf_markdown::MarkdownDocument::headings`].
    pub index: usize,
    pub level: u8,
    pub text: String,
    /// 1-based start line in the Markdown source document.
    pub line: u32,
    pub children: Vec<OutlineNode>,
}

/// Builds a nested heading tree from a flat document-order slice of [`OutlineHeading`]s.
///
/// Each heading attaches beneath the nearest preceding heading with a strictly smaller level,
/// gracefully handling skipped levels (e.g. `H1 -> H3 -> H2`) and documents that begin at `H2+`.
pub fn build_outline_tree(headings: &[OutlineHeading]) -> Vec<OutlineNode> {
    let mut roots: Vec<OutlineNode> = Vec::new();
    let mut stack: Vec<OutlineNode> = Vec::new();

    for (index, heading) in headings.iter().enumerate() {
        let text = heading.text.trim();
        let node = OutlineNode {
            index,
            level: heading.level.clamp(1, 6),
            text: if text.is_empty() {
                "未命名标题".to_string()
            } else {
                text.to_string()
            },
            line: heading.range.start_line.max(1),
            children: Vec::new(),
        };

        while stack.last().is_some_and(|top| top.level >= node.level) {
            if let Some(finished) = stack.pop() {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            }
        }
        stack.push(node);
    }

    while let Some(finished) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    roots
}

fn node_text_matches(text: &str, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let hay = text.to_lowercase();
    tokens.iter().all(|tok| hay.contains(tok.as_str()))
}

fn tokenize_query(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|part| part.to_lowercase())
        .collect()
}

/// Filters an outline tree by whitespace-separated case-insensitive tokens, keeping ancestor nodes
/// whenever any descendant matches so hierarchy context stays legible.
pub fn filter_outline_tree(nodes: &[OutlineNode], query: &str) -> Vec<OutlineNode> {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return nodes.to_vec();
    }
    filter_nodes_with_tokens(nodes, &tokens)
}

fn filter_nodes_with_tokens(nodes: &[OutlineNode], tokens: &[String]) -> Vec<OutlineNode> {
    let mut out = Vec::new();
    for node in nodes {
        let filtered_children = filter_nodes_with_tokens(&node.children, tokens);
        if node_text_matches(&node.text, tokens) || !filtered_children.is_empty() {
            out.push(OutlineNode {
                index: node.index,
                level: node.level,
                text: node.text.clone(),
                line: node.line,
                children: filtered_children,
            });
        }
    }
    out
}

/// Returns `(heading_index, line_1based)` for the first heading whose own text matches `query`.
pub fn first_matching_heading(nodes: &[OutlineNode], query: &str) -> Option<(usize, u32)> {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return nodes.first().map(|n| (n.index, n.line));
    }
    find_first_match_with_tokens(nodes, &tokens)
}

fn find_first_match_with_tokens(nodes: &[OutlineNode], tokens: &[String]) -> Option<(usize, u32)> {
    for node in nodes {
        if node_text_matches(&node.text, tokens) {
            return Some((node.index, node.line));
        }
        if let Some(found) = find_first_match_with_tokens(&node.children, tokens) {
            return Some(found);
        }
    }
    None
}

/// Collects the indices of every node in `nodes` that has at least one child.
pub fn collect_collapsible_indices(nodes: &[OutlineNode], out: &mut Vec<usize>) {
    for node in nodes {
        if !node.children.is_empty() {
            out.push(node.index);
            collect_collapsible_indices(&node.children, out);
        }
    }
}

/// Returns the ancestor heading indices (outermost first) leading to `target_index`.
pub fn ancestor_indices_of(nodes: &[OutlineNode], target_index: usize) -> Vec<usize> {
    let mut path = Vec::new();
    if find_ancestor_path(nodes, target_index, &mut path) {
        path
    } else {
        Vec::new()
    }
}

fn find_ancestor_path(nodes: &[OutlineNode], target_index: usize, path: &mut Vec<usize>) -> bool {
    for node in nodes {
        if node.index == target_index {
            return true;
        }
        if !node.children.is_empty() {
            path.push(node.index);
            if find_ancestor_path(&node.children, target_index, path) {
                return true;
            }
            path.pop();
        }
    }
    false
}

/// Returns `true` if `node` or any of its descendants has `index == target_index`.
pub fn subtree_contains_index(node: &OutlineNode, target_index: usize) -> bool {
    node.index == target_index
        || node
            .children
            .iter()
            .any(|child| subtree_contains_index(child, target_index))
}

/// Resolves the active heading index for a 1-based editor cursor line.
pub fn active_heading_for_line(headings: &[OutlineHeading], line_1based: u32) -> Option<usize> {
    if headings.is_empty() {
        return None;
    }
    let line = line_1based.max(1);
    let mut active = 0usize;
    for (idx, h) in headings.iter().enumerate() {
        if h.range.start_line <= line {
            active = idx;
        } else {
            break;
        }
    }
    Some(active)
}

impl WeftleafApp {
    pub(crate) fn current_active_outline_heading(
        &self,
        headings: &[OutlineHeading],
        cx: &gpui_kit::App,
    ) -> Option<usize> {
        if headings.is_empty() {
            return None;
        }
        let cursor_line = self.editor.cursor_line(cx);
        match self.view_mode {
            ViewMode::Source => active_heading_for_line(headings, cursor_line),
            ViewMode::Reading | ViewMode::Preview => self
                .preview_scroll
                .active_heading_index()
                .filter(|&idx| idx < headings.len())
                .or_else(|| active_heading_for_line(headings, cursor_line)),
        }
    }

    pub(crate) fn toggle_outline_collapse(&mut self, heading_index: usize, cx: &mut Context<Self>) {
        if !self.outline_collapsed.remove(&heading_index) {
            self.outline_collapsed.insert(heading_index);
        }
        cx.notify();
    }

    pub(crate) fn render_right_sidebar(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = self.palette;
        let body = match self.inspector_tab {
            InspectorTab::Backlinks => self.render_backlinks_tab(cx).into_any_element(),
            InspectorTab::OutgoingLinks => self.render_outgoing_links_tab(cx).into_any_element(),
            InspectorTab::Tags => self.render_tags_tab(cx).into_any_element(),
            InspectorTab::Properties => self.render_properties_tab(cx).into_any_element(),
            InspectorTab::Outline => self.render_outline_tab(cx).into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .w(px(RIGHT_SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .bg(p.sidebar_bg)
            .border_l_1()
            .border_color(p.border)
            .px(px(8.0))
            .pt(px(8.0))
            .pb(px(8.0))
            .gap(px(8.0))
            .child(body)
    }

    fn render_outline_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette;
        let has_note = self.session.is_some();
        let headings = self
            .current_parsed_markdown(cx)
            .map(|parsed| parsed.headings.clone())
            .unwrap_or_default();
        let active_heading = self.current_active_outline_heading(&headings, cx);

        let full_tree = build_outline_tree(&headings);
        let filter_query = self
            .outline_filter_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let is_filtering = !filter_query.is_empty();
        let visible_tree = if is_filtering {
            filter_outline_tree(&full_tree, &filter_query)
        } else {
            full_tree
        };

        let mut collapsible_ids = Vec::new();
        collect_collapsible_indices(&visible_tree, &mut collapsible_ids);
        let has_collapsible = !collapsible_ids.is_empty();
        let all_collapsed = has_collapsible
            && !is_filtering
            && collapsible_ids
                .iter()
                .all(|id| self.outline_collapsed.contains(id));

        let search_active = self.outline_search_open || is_filtering;
        let collapse_ids_for_click = collapsible_ids.clone();
        let headings_empty = headings.is_empty();

        // Compact centered icon toolbar (matches Obsidian Outline header)
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                toolbar_icon_button(
                    "outline-search-toggle",
                    WeftleafIcon::Search,
                    if self.outline_search_open {
                        "关闭标题筛选"
                    } else {
                        "筛选标题"
                    },
                )
                .disabled(headings_empty && !self.outline_search_open)
                .selected(search_active)
                .when(search_active, |b| b.text_color(p.icon_active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_outline_search(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "outline-locate-active",
                    WeftleafIcon::LocateFixed,
                    "定位当前标题",
                )
                .disabled(headings_empty)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.locate_active_outline_heading(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "outline-collapse-all",
                    if all_collapsed {
                        WeftleafIcon::ChevronsUpDown
                    } else {
                        WeftleafIcon::ChevronsDownUp
                    },
                    if all_collapsed {
                        "全部展开"
                    } else {
                        "全部折叠"
                    },
                )
                .disabled(!has_collapsible || is_filtering)
                .on_click(cx.listener(move |view, _, _, cx| {
                    if all_collapsed {
                        view.outline_collapsed.clear();
                    } else {
                        view.outline_collapsed = collapse_ids_for_click
                            .iter()
                            .copied()
                            .collect::<HashSet<_>>();
                    }
                    cx.notify();
                })),
            );

        let mut list_body = div()
            .id("outline-scroll")
            .track_scroll(&self.outline_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(1.0))
            .overflow_y_scroll();

        if !has_note {
            list_body = list_body.child(inspector_empty_state(
                "未打开笔记",
                "打开 Markdown 笔记后可在这里查看目录大纲",
                p,
            ));
        } else if headings.is_empty() {
            list_body = list_body.child(inspector_empty_state(
                "当前笔记暂无大纲",
                "使用 # 添加标题后会在这里生成目录",
                p,
            ));
        } else if visible_tree.is_empty() {
            list_body = list_body.child(
                div()
                    .px(px(10.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child("没有匹配的标题"),
            );
        } else {
            list_body = list_body.child(self.render_outline_level(
                &visible_tree,
                active_heading,
                is_filtering,
                cx,
            ));
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.0))
            .child(toolbar)
            .when(self.outline_search_open, |el| {
                el.child(
                    Input::new(&self.outline_filter_input)
                        .cleanable(true)
                        .prefix(
                            sized_icon(WeftleafIcon::Search, icon_size::INLINE).text_color(p.icon),
                        ),
                )
            })
            .child(list_body)
    }

    fn render_backlinks_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette;
        let has_note = self.session.is_some();
        let query = self
            .inspector_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let search_active = self.inspector_search_open || !query.is_empty();
        let backlinks = self
            .note_metadata
            .as_ref()
            .map(|m| m.backlinks.clone())
            .unwrap_or_default();
        let filtered: Vec<_> = backlinks
            .iter()
            .filter(|entry| {
                if query.is_empty() {
                    return true;
                }
                entry.source_title.to_lowercase().contains(&query)
                    || entry.source_relative_path.to_lowercase().contains(&query)
                    || entry.snippet.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                toolbar_icon_button(
                    "inspector-backlinks-search",
                    WeftleafIcon::Search,
                    if self.inspector_search_open {
                        "关闭筛选"
                    } else {
                        "筛选反向链接"
                    },
                )
                .disabled(!has_note && !self.inspector_search_open)
                .selected(search_active)
                .when(search_active, |b| b.text_color(p.icon_active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_inspector_search(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "inspector-backlinks-refresh",
                    WeftleafIcon::RefreshCw,
                    "刷新反向链接",
                )
                .disabled(!has_note)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.refresh_active_note_metadata(window, cx);
                })),
            );

        let mut list_body = div()
            .id("inspector-backlinks-scroll")
            .track_scroll(&self.inspector_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(4.0))
            .overflow_y_scroll();

        if !has_note {
            list_body = list_body.child(inspector_empty_state(
                "未打开笔记",
                "打开 Markdown 笔记后可查看引用当前笔记的反向链接",
                p,
            ));
        } else if backlinks.is_empty() {
            list_body = list_body.child(inspector_empty_state(
                "暂无反向链接",
                "其他笔记使用 [[双链]] 指向当前笔记后会显示在这里",
                p,
            ));
        } else {
            list_body = list_body.child(inspector_section_header("链接提及", filtered.len(), p));
            if filtered.is_empty() {
                list_body = list_body.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child("没有匹配的反向链接"),
                );
            } else {
                let clear = p.hover_bg.opacity(0.0);
                for (idx, entry) in filtered.into_iter().enumerate() {
                    let title = if entry.source_title.trim().is_empty() {
                        let name = entry
                            .source_relative_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&entry.source_relative_path);
                        display_note_name(name).to_string()
                    } else {
                        entry.source_title.clone()
                    };
                    let subtitle = if entry.heading_path.is_empty() {
                        entry.source_relative_path.clone()
                    } else {
                        format!(
                            "{} › {}",
                            entry.source_relative_path,
                            entry.heading_path.join(" › ")
                        )
                    };
                    let snippet = entry.snippet.trim().to_string();
                    let source_id = entry.source_id;
                    let source_revision = entry.source_revision;
                    let range = entry.range;
                    let expected_heading = entry.heading_path.last().cloned();

                    let row = div()
                        .id(("inspector-backlink", idx))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.verify_and_open_indexed_location(
                                source_id,
                                source_revision.clone(),
                                range,
                                expected_heading.clone(),
                                window,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui_rem(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(ui_rem(11.0))
                                        .text_color(p.text_secondary)
                                        .child(format!("L{}", range.start_line)),
                                ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_rem(11.0))
                                .text_color(p.text_secondary)
                                .child(subtitle),
                        )
                        .when(!snippet.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(ui_rem(11.5))
                                    .line_height(relative(1.4))
                                    .text_color(mix(p.text_primary, p.text_secondary, 0.35))
                                    .child(snippet),
                            )
                        });

                    list_body = list_body.child(HoverFill::new(
                        ("inspector-backlink-fill", idx),
                        row,
                        clear,
                        p.hover_bg,
                    ));
                }
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.0))
            .child(toolbar)
            .when(self.inspector_search_open, |el| {
                el.child(
                    Input::new(&self.inspector_filter_input)
                        .cleanable(true)
                        .prefix(
                            sized_icon(WeftleafIcon::Search, icon_size::INLINE).text_color(p.icon),
                        ),
                )
            })
            .child(list_body)
    }

    fn render_outgoing_links_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette;
        let has_note = self.session.is_some();
        let query = self
            .inspector_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let search_active = self.inspector_search_open || !query.is_empty();
        let outgoing = self
            .note_metadata
            .as_ref()
            .map(|m| m.outgoing_links.clone())
            .unwrap_or_default();
        let filtered: Vec<_> = outgoing
            .iter()
            .filter(|item| {
                if query.is_empty() {
                    return true;
                }
                let resolved_title = item
                    .resolved
                    .as_ref()
                    .and_then(|r| r.title.as_deref())
                    .unwrap_or("");
                let resolved_path = item
                    .resolved
                    .as_ref()
                    .map(|r| r.relative_path.as_str())
                    .unwrap_or("");
                item.link.raw_target.to_lowercase().contains(&query)
                    || item.link.target_path.to_lowercase().contains(&query)
                    || resolved_title.to_lowercase().contains(&query)
                    || resolved_path.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                toolbar_icon_button(
                    "inspector-outgoing-search",
                    WeftleafIcon::Search,
                    if self.inspector_search_open {
                        "关闭筛选"
                    } else {
                        "筛选出链"
                    },
                )
                .disabled(!has_note && !self.inspector_search_open)
                .selected(search_active)
                .when(search_active, |b| b.text_color(p.icon_active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_inspector_search(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "inspector-outgoing-refresh",
                    WeftleafIcon::RefreshCw,
                    "刷新出链",
                )
                .disabled(!has_note)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.refresh_active_note_metadata(window, cx);
                })),
            );

        let mut list_body = div()
            .id("inspector-outgoing-scroll")
            .track_scroll(&self.inspector_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(2.0))
            .overflow_y_scroll();

        if !has_note {
            list_body = list_body.child(inspector_empty_state(
                "未打开笔记",
                "打开 Markdown 笔记后可查看当前笔记中的出链",
                p,
            ));
        } else if outgoing.is_empty() {
            list_body = list_body.child(inspector_empty_state(
                "当前笔记暂无出链",
                "在正文中添加 [[双链]] 或 Markdown 链接后会显示在这里",
                p,
            ));
        } else {
            list_body = list_body.child(inspector_section_header("出链", filtered.len(), p));
            if filtered.is_empty() {
                list_body = list_body.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child("没有匹配的出链"),
                );
            } else {
                let clear = p.hover_bg.opacity(0.0);
                for (idx, item) in filtered.into_iter().enumerate() {
                    let primary_label = item
                        .resolved
                        .as_ref()
                        .and_then(|r| r.title.as_deref())
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            if !item.link.target_path.trim().is_empty() {
                                item.link.target_path.clone()
                            } else {
                                item.link.raw_target.clone()
                            }
                        });
                    let secondary = item
                        .resolved
                        .as_ref()
                        .map(|r| r.relative_path.clone())
                        .filter(|path| path != &primary_label);
                    let status_badge: Option<(&'static str, gpui_kit::Hsla)> = match item.status {
                        LinkResolutionStatus::Resolved => None,
                        LinkResolutionStatus::Unresolved => Some(("未创建", p.text_secondary)),
                        LinkResolutionStatus::Ambiguous => Some(("同名", p.status_warn)),
                        LinkResolutionStatus::External => Some(("外部", p.accent)),
                        LinkResolutionStatus::Blocked => Some(("已拦截", p.status_err)),
                    };
                    let kind = item.link.kind;
                    let raw_target = item.link.raw_target.clone();
                    let line = item.link.range.start_line;

                    let row = div()
                        .id(("inspector-outgoing", idx))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.activate_link(kind, raw_target.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui_rem(13.0))
                                        .text_color(
                                            if item.status == LinkResolutionStatus::Unresolved {
                                                p.text_secondary
                                            } else {
                                                p.text_primary
                                            },
                                        )
                                        .child(primary_label),
                                )
                                .when_some(status_badge, |el, (label, color)| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(p.hover_bg)
                                            .text_size(ui_rem(10.5))
                                            .text_color(color)
                                            .child(label),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(ui_rem(11.0))
                                        .text_color(p.text_secondary)
                                        .child(format!("L{line}")),
                                ),
                        )
                        .when_some(secondary, |el, sub| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(sub),
                            )
                        });

                    list_body = list_body.child(HoverFill::new(
                        ("inspector-outgoing-fill", idx),
                        row,
                        clear,
                        p.hover_bg,
                    ));
                }
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.0))
            .child(toolbar)
            .when(self.inspector_search_open, |el| {
                el.child(
                    Input::new(&self.inspector_filter_input)
                        .cleanable(true)
                        .prefix(
                            sized_icon(WeftleafIcon::Search, icon_size::INLINE).text_color(p.icon),
                        ),
                )
            })
            .child(list_body)
    }

    fn render_tags_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette;
        let has_vault = self.vault.is_some();
        let query = self
            .inspector_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let search_active = self.inspector_search_open || !query.is_empty();
        let sort_by_count = self.inspector_tag_sort_by_count;

        let mut tags: Vec<_> = self
            .vault_tags
            .iter()
            .filter(|t| query.is_empty() || t.tag.to_lowercase().contains(&query))
            .cloned()
            .collect();
        if sort_by_count {
            tags.sort_by(|a, b| {
                b.note_count
                    .cmp(&a.note_count)
                    .then_with(|| a.tag.cmp(&b.tag))
            });
        } else {
            tags.sort_by(|a, b| a.tag.cmp(&b.tag));
        }

        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                toolbar_icon_button(
                    "inspector-tags-search",
                    WeftleafIcon::Search,
                    if self.inspector_search_open {
                        "关闭筛选"
                    } else {
                        "筛选标签"
                    },
                )
                .disabled(!has_vault && !self.inspector_search_open)
                .selected(search_active)
                .when(search_active, |b| b.text_color(p.icon_active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_inspector_search(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "inspector-tags-sort",
                    if sort_by_count {
                        WeftleafIcon::ArrowDownWideNarrow
                    } else {
                        WeftleafIcon::ArrowUpNarrowWide
                    },
                    if sort_by_count {
                        "当前：按出现次数排序（点击切换为按名称）"
                    } else {
                        "当前：按名称排序（点击切换为按次数）"
                    },
                )
                .disabled(self.vault_tags.is_empty())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.inspector_tag_sort_by_count = !view.inspector_tag_sort_by_count;
                    cx.notify();
                })),
            )
            .child(
                toolbar_icon_button(
                    "inspector-tags-refresh",
                    WeftleafIcon::RefreshCw,
                    "刷新标签",
                )
                .disabled(!has_vault)
                .on_click(cx.listener(|view, _, window, cx| {
                    if let Some(vid) = view.vault.as_ref().map(|v| v.vault_id) {
                        view.load_vault_tags(vid, window, cx);
                    }
                })),
            );

        let mut list_body = div()
            .id("inspector-tags-scroll")
            .track_scroll(&self.inspector_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(2.0))
            .overflow_y_scroll();

        if !has_vault {
            list_body = list_body.child(inspector_empty_state(
                "未打开仓库",
                "打开仓库后可查看全库标签统计",
                p,
            ));
        } else if self.vault_tags.is_empty() {
            list_body = list_body.child(inspector_empty_state(
                "暂无标签",
                "支持 YAML frontmatter tags 与正文 #标签",
                p,
            ));
        } else if tags.is_empty() {
            list_body = list_body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child("没有匹配的标签"),
            );
        } else {
            let clear = p.hover_bg.opacity(0.0);
            for (idx, t) in tags.into_iter().enumerate() {
                let tag_name = t.tag.clone();
                let row = div()
                    .id(("inspector-tag", idx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .w_full()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(radius::SM)
                    .text_size(ui_rem(13.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_search_with_tag(tag_name.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(p.accent)
                            .child(format!("#{}", t.tag)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .rounded_full()
                            .bg(p.hover_bg)
                            .text_size(ui_rem(11.0))
                            .text_color(p.text_secondary)
                            .child(format!("{}", t.note_count)),
                    );

                list_body = list_body.child(HoverFill::new(
                    ("inspector-tag-fill", idx),
                    row,
                    clear,
                    p.hover_bg,
                ));
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.0))
            .child(toolbar)
            .when(self.inspector_search_open, |el| {
                el.child(
                    Input::new(&self.inspector_filter_input)
                        .cleanable(true)
                        .prefix(
                            sized_icon(WeftleafIcon::Search, icon_size::INLINE).text_color(p.icon),
                        ),
                )
            })
            .child(list_body)
    }

    fn render_properties_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette;
        let has_note = self.session.is_some();
        let can_add_property = self.session.as_ref().is_some_and(|s| {
            !s.is_readonly() && weftleaf_core::is_markdown_path(&s.relative_path)
        });
        let frontmatter = self
            .current_parsed_markdown(cx)
            .and_then(|parsed| parsed.frontmatter.clone());
        let query = self
            .inspector_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let search_active = self.inspector_search_open || !query.is_empty();
        let has_props = frontmatter
            .as_ref()
            .is_some_and(|fm| !fm.properties.is_empty());

        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                toolbar_icon_button(
                    "inspector-props-add",
                    WeftleafIcon::CirclePlus,
                    "增加笔记属性",
                )
                .disabled(!can_add_property)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.open_add_property_dialog(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "inspector-props-search",
                    WeftleafIcon::Search,
                    if self.inspector_search_open {
                        "关闭筛选"
                    } else {
                        "筛选属性"
                    },
                )
                .disabled(!has_props && !self.inspector_search_open)
                .selected(search_active)
                .when(search_active, |b| b.text_color(p.icon_active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_inspector_search(window, cx);
                })),
            );

        let mut list_body = div()
            .id("inspector-props-scroll")
            .track_scroll(&self.inspector_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(4.0))
            .overflow_y_scroll();

        if !has_note {
            list_body = list_body.child(inspector_empty_state(
                "未打开笔记",
                "打开 Markdown 笔记后可查看该笔记的 YAML 属性",
                p,
            ));
        } else if let Some(fm) = frontmatter
            && !fm.properties.is_empty()
        {
            let fm_line = fm.range.start_line.max(1);
            let filtered: Vec<_> = fm
                .properties
                .into_iter()
                .filter(|prop| {
                    if query.is_empty() {
                        return true;
                    }
                    if prop.key.to_lowercase().contains(&query) {
                        return true;
                    }
                    match &prop.value {
                        FrontmatterValue::Scalar(v) | FrontmatterValue::Nested(v) => {
                            v.to_lowercase().contains(&query)
                        }
                        FrontmatterValue::List(items) => items
                            .iter()
                            .any(|item| item.to_lowercase().contains(&query)),
                    }
                })
                .collect();

            if filtered.is_empty() {
                list_body = list_body.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child("没有匹配的属性"),
                );
            } else {
                let clear = p.hover_bg.opacity(0.0);
                for (idx, prop) in filtered.into_iter().enumerate() {
                    let key_lower = prop.key.to_ascii_lowercase();
                    let is_tags_prop = matches!(key_lower.as_str(), "tags" | "tag");
                    let lead_icon = match key_lower.as_str() {
                        "tags" | "tag" => WeftleafIcon::Tags,
                        "aliases" | "alias" => WeftleafIcon::ExternalLink,
                        _ => match &prop.value {
                            FrontmatterValue::List(_) => WeftleafIcon::ListOutline,
                            FrontmatterValue::Scalar(_) | FrontmatterValue::Nested(_) => {
                                WeftleafIcon::FileText
                            }
                        },
                    };
                    let count_badge = match &prop.value {
                        FrontmatterValue::List(items) => Some(items.len()),
                        FrontmatterValue::Scalar(_) | FrontmatterValue::Nested(_) => None,
                    };

                    let mut card = div()
                        .id(("inspector-prop", idx))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.jump_editor_to_line(fm_line, window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            sized_icon(lead_icon, icon_size::LIST)
                                                .text_color(p.icon),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui_rem(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_primary)
                                                .child(prop.key.clone()),
                                        ),
                                )
                                .when_some(count_badge, |el, count| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .text_size(ui_rem(11.5))
                                            .text_color(p.text_secondary)
                                            .child(format!("{count}")),
                                    )
                                }),
                        );

                    match prop.value {
                        FrontmatterValue::List(items) if !items.is_empty() => {
                            let mut chips = div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(4.0))
                                .pl(px(25.0));
                            for (chip_idx, item) in items.into_iter().enumerate() {
                                if is_tags_prop {
                                    let normalized = item.trim_start_matches('#').to_string();
                                    chips = chips.child(
                                        div()
                                            .id(("inspector-prop-tag", idx * 1000 + chip_idx))
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .bg(p.selected_bg)
                                            .text_size(ui_rem(11.5))
                                            .text_color(p.accent)
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                cx.stop_propagation();
                                                view.open_search_with_tag(
                                                    normalized.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(format!("#{}", item.trim_start_matches('#'))),
                                    );
                                } else {
                                    chips = chips.child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(radius::XS)
                                            .bg(p.hover_bg)
                                            .text_size(ui_rem(11.5))
                                            .text_color(p.text_primary)
                                            .child(item),
                                    );
                                }
                            }
                            card = card.child(chips);
                        }
                        FrontmatterValue::List(_) => {
                            card = card.child(
                                div()
                                    .pl(px(25.0))
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child("空列表"),
                            );
                        }
                        FrontmatterValue::Scalar(val) | FrontmatterValue::Nested(val) => {
                            card = card.child(
                                div()
                                    .pl(px(25.0))
                                    .text_size(ui_rem(12.0))
                                    .line_height(relative(1.4))
                                    .text_color(p.text_secondary)
                                    .child(if val.trim().is_empty() {
                                        "（空）".to_string()
                                    } else {
                                        val
                                    }),
                            );
                        }
                    }

                    list_body = list_body.child(HoverFill::new(
                        ("inspector-prop-fill", idx),
                        card,
                        clear,
                        p.hover_bg,
                    ));
                }
            }
        } else {
            list_body = list_body
                .child(inspector_empty_state(
                    "当前笔记暂无属性",
                    "可在笔记顶部使用 YAML frontmatter（---）定义 aliases、tags 等属性",
                    p,
                ))
                .when(can_add_property, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_center()
                            .pt(px(2.0))
                            .child(
                                Button::new("inspector-props-empty-add")
                                    .ghost()
                                    .compact()
                                    .icon(sized_icon(WeftleafIcon::CirclePlus, 14.0))
                                    .label("增加笔记属性")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.open_add_property_dialog(window, cx);
                                    })),
                            ),
                    )
                });
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.0))
            .child(toolbar)
            .when(self.inspector_search_open, |el| {
                el.child(
                    Input::new(&self.inspector_filter_input)
                        .cleanable(true)
                        .prefix(
                            sized_icon(WeftleafIcon::Search, icon_size::INLINE).text_color(p.icon),
                        ),
                )
            })
            .child(list_body)
    }

    fn render_outline_level(
        &self,
        nodes: &[OutlineNode],
        active_heading: Option<usize>,
        force_expand: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let clear = p.hover_bg.opacity(0.0);
        let inactive_text = mix(p.text_primary, p.text_secondary, 0.30);
        let level_has_branch = nodes.iter().any(|n| !n.children.is_empty());

        let mut column = div().flex().flex_col().gap(px(1.0));

        for node in nodes {
            let node_index = node.index;
            let target_line = node.line;
            let has_children = !node.children.is_empty();
            let is_collapsed = !force_expand && self.outline_collapsed.contains(&node_index);
            let is_active = active_heading.is_some_and(|active| {
                active == node_index || (is_collapsed && subtree_contains_index(node, active))
            });

            let mut row = div()
                .id(("outline-h", node_index))
                .relative()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(4.0))
                .w_full()
                .min_h(px(28.0))
                .pl(px(if level_has_branch { 4.0 } else { 10.0 }))
                .pr(px(8.0))
                .py(px(4.5))
                .rounded(radius::SM)
                .text_size(px(13.0))
                .text_color(if is_active {
                    p.text_primary
                } else {
                    inactive_text
                })
                .when(is_active, |el| el.font_weight(FontWeight::MEDIUM))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.jump_to_outline_heading(node_index, target_line, window, cx);
                }));

            if is_active && self.outline_scroll_to_active_pending.get() {
                let pending = Rc::clone(&self.outline_scroll_to_active_pending);
                let outline_scroll = self.outline_scroll.clone();
                row = row.child(
                    canvas(
                        move |bounds, window, _| {
                            if !pending.replace(false) {
                                return;
                            }
                            let viewport = outline_scroll.bounds();
                            let viewport_h: f32 = viewport.size.height.into();
                            if viewport_h <= 0.0 {
                                return;
                            }
                            let unscrolled_top: f32 =
                                (bounds.origin.y - window.element_offset().y).into();
                            let viewport_top: f32 = viewport.top().into();
                            let max_y: f32 = outline_scroll.max_offset().y.into();
                            let target_y = (viewport_top + viewport_h * 0.25 - unscrolled_top)
                                .clamp(-max_y.max(0.0), 0.0);
                            outline_scroll.set_offset(point(px(0.0), px(target_y)));
                            window.refresh();
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_0(),
                );
            }

            if has_children {
                row = row.child(
                    div()
                        .id(("outline-chevron", node_index))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .w(px(18.0))
                        .h(px(18.0))
                        .mt(px(1.0))
                        .rounded(radius::XS)
                        .text_color(p.icon)
                        .hover(|s| s.text_color(p.icon_hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.toggle_outline_collapse(node_index, cx);
                        }))
                        .child(sized_icon(
                            if is_collapsed {
                                WeftleafIcon::ChevronRight
                            } else {
                                WeftleafIcon::ChevronDown
                            },
                            icon_size::LIST,
                        )),
                );
            } else if level_has_branch {
                row = row.child(div().flex_none().w(px(18.0)));
            }

            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.4))
                    .child(node.text.clone()),
            );

            let (rest_bg, hover_bg) = if is_active {
                (p.selected_bg, p.selected_bg)
            } else {
                (clear, p.hover_bg)
            };

            column = column.child(HoverFill::new(
                ("outline-h-fill", node_index),
                row,
                rest_bg,
                hover_bg,
            ));

            if has_children && !is_collapsed {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .ml(px(13.0))
                        .pl(px(6.0))
                        .border_l_1()
                        .border_color(p.border)
                        .child(self.render_outline_level(
                            &node.children,
                            active_heading,
                            force_expand,
                            cx,
                        )),
                );
            }
        }

        column
    }
}

fn inspector_section_header(
    title: &'static str,
    count: usize,
    p: crate::theme::WeftleafPalette,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(10.0))
        .py(px(4.0))
        .child(
            div()
                .text_size(ui_rem(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_secondary)
                .child(title),
        )
        .child(
            div()
                .px(px(6.0))
                .rounded_full()
                .bg(p.hover_bg)
                .text_size(ui_rem(11.0))
                .text_color(p.text_secondary)
                .child(format!("{count}")),
        )
}

fn inspector_empty_state(
    title: &'static str,
    hint: &'static str,
    p: crate::theme::WeftleafPalette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .px(px(10.0))
        .py(px(12.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.5))
                .line_height(relative(1.4))
                .text_color(p.text_secondary.opacity(0.8))
                .child(hint),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_markdown::LineRange;

    fn heading(level: u8, text: &str, line: u32) -> OutlineHeading {
        OutlineHeading {
            level,
            text: text.to_string(),
            range: LineRange {
                start_line: line,
                end_line: line,
            },
        }
    }

    #[test]
    fn builds_nested_hierarchy_for_standard_and_skipped_levels() {
        let headings = vec![
            heading(1, "总览", 1),
            heading(2, "1. 原始条件", 4),
            heading(2, "2. 第一阶段", 10),
            heading(4, "2.1 跳过 H3 的子节", 15),
            heading(3, "2.2 回到 H3", 20),
            heading(1, "结语", 30),
        ];

        let tree = build_outline_tree(&headings);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].text, "总览");
        assert_eq!(tree[0].children.len(), 2);
        assert_eq!(tree[0].children[0].text, "1. 原始条件");
        assert_eq!(tree[0].children[1].text, "2. 第一阶段");
        assert_eq!(tree[0].children[1].children.len(), 2);
        assert_eq!(tree[0].children[1].children[0].text, "2.1 跳过 H3 的子节");
        assert_eq!(tree[0].children[1].children[1].text, "2.2 回到 H3");
        assert_eq!(tree[1].text, "结语");
        assert_eq!(tree[1].index, 5);
    }

    #[test]
    fn builds_tree_when_document_starts_with_h2_then_h1() {
        let headings = vec![
            heading(2, "前置", 1),
            heading(3, "细节", 3),
            heading(1, "主标题", 8),
            heading(2, "正文", 12),
        ];
        let tree = build_outline_tree(&headings);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].text, "前置");
        assert_eq!(tree[0].children.len(), 1);
        assert_eq!(tree[1].text, "主标题");
        assert_eq!(tree[1].children.len(), 1);
    }

    #[test]
    fn filter_preserves_ancestors_and_finds_first_direct_match() {
        let headings = vec![
            heading(1, "信息论", 1),
            heading(2, "1. 原始条件", 5),
            heading(2, "2. 第一阶段：收到 0", 12),
            heading(2, "3. 与非平均互信息链式法则的联系", 20),
        ];
        let tree = build_outline_tree(&headings);

        let filtered = filter_outline_tree(&tree, "互信息 链式");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].text, "信息论");
        assert_eq!(filtered[0].children.len(), 1);
        assert_eq!(
            filtered[0].children[0].text,
            "3. 与非平均互信息链式法则的联系"
        );

        // First direct match jumps to heading index 3 (line 20), not the ancestor H1.
        assert_eq!(
            first_matching_heading(&filtered, "互信息 链式"),
            Some((3, 20))
        );
    }

    #[test]
    fn ancestor_indices_and_collapsible_indices_work() {
        let headings = vec![
            heading(1, "A", 1),
            heading(2, "B", 2),
            heading(3, "C", 3),
            heading(2, "D", 4),
        ];
        let tree = build_outline_tree(&headings);

        let mut collapsible = Vec::new();
        collect_collapsible_indices(&tree, &mut collapsible);
        assert_eq!(collapsible, vec![0, 1]);

        assert_eq!(ancestor_indices_of(&tree, 2), vec![0, 1]);
        assert_eq!(ancestor_indices_of(&tree, 3), vec![0]);
        assert_eq!(ancestor_indices_of(&tree, 0), Vec::<usize>::new());
        assert!(subtree_contains_index(&tree[0], 2));
        assert!(!subtree_contains_index(&tree[0].children[1], 2));
    }

    #[test]
    fn active_heading_for_line_selects_nearest_preceding_heading() {
        let headings = vec![
            heading(1, "H1", 5),
            heading(2, "H2", 15),
            heading(2, "H3", 30),
        ];
        assert_eq!(active_heading_for_line(&headings, 1), Some(0));
        assert_eq!(active_heading_for_line(&headings, 5), Some(0));
        assert_eq!(active_heading_for_line(&headings, 14), Some(0));
        assert_eq!(active_heading_for_line(&headings, 15), Some(1));
        assert_eq!(active_heading_for_line(&headings, 99), Some(2));
        assert_eq!(active_heading_for_line(&[], 10), None);
    }

    #[test]
    fn inspector_tab_defaults_to_outline_and_lists_all_five_tabs() {
        assert_eq!(InspectorTab::default(), InspectorTab::Outline);
        assert_eq!(
            InspectorTab::ALL,
            &[
                InspectorTab::Backlinks,
                InspectorTab::OutgoingLinks,
                InspectorTab::Tags,
                InspectorTab::Properties,
                InspectorTab::Outline,
            ]
        );
    }
}
