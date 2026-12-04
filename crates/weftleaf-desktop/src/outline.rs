//! Hierarchical document outline model and right-sidebar Outline Preview panel.
//!
//! Renders an Obsidian-inspired collapsible heading tree with vertical indent guides, live active
//! heading highlight, inline heading search/filter, locate-active-heading, and collapse/expand all.
//! Clicking any heading jumps directly to the matching position in Preview, Split, or Source mode.

use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::input::Input;
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, canvas, div, point, px,
    relative,
};
use weftleaf_markdown::OutlineHeading;

use crate::icons::{WeftleafIcon, icon_size, sized_icon, toolbar_icon_button};
use crate::theme::radius;
use crate::ui::{HoverFill, mix};
use crate::view_models::ViewMode;
use crate::views::WeftleafApp;

/// Right outline sidebar width (matches the left file-tree sidebar).
const OUTLINE_SIDEBAR_WIDTH: f32 = 264.0;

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
            ViewMode::Preview | ViewMode::Split => self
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

    pub(crate) fn render_outline_panel(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = self.palette;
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

        // Compact centered icon toolbar (matches left sidebar and Obsidian Outline header)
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

        if headings.is_empty() {
            list_body = list_body.child(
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
                            .child("当前笔记暂无大纲"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary.opacity(0.8))
                            .child("使用 # 添加标题后会在这里生成目录"),
                    ),
            );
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
            .w(px(OUTLINE_SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .bg(p.sidebar_bg)
            .border_l_1()
            .border_color(p.border)
            .px(px(8.0))
            .pt(px(8.0))
            .pb(px(8.0))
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
}
