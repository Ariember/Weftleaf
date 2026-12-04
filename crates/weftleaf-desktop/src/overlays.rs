//! Contextual right inspector (Outline / Backlinks / Outgoing Links) and keyboard-driven overlays
//! (Quick Open `Ctrl+P`, Global Search `Ctrl+Shift+F`, Command Palette `Ctrl+Shift+P`,
//! Ambiguous Link Chooser, and Unresolved Link Creator).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, Context, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use weftleaf_core::{LinkResolutionStatus, ResolvedLinkTarget, SearchHit};

use crate::icons::{WeftleafIcon, compact_icon_button};
use crate::theme::{WeftleafPalette, radius};
use crate::ui::{HoverFill, Segmented, elevation, motion};
use crate::view_models::{ActiveOverlay, InspectorTab, ViewMode};
use crate::views::WeftleafApp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommandId {
    QuickOpen,
    GlobalSearch,
    NewNote,
    NewTab,
    CloseTab,
    CloseOtherTabs,
    TogglePinTab,
    NextTab,
    PrevTab,
    SaveNote,
    OpenVault,
    ToggleSidebar,
    ToggleInspector,
    ToggleGraph,
    ModeSource,
    ModeSplit,
    ModePreview,
    ToggleMermaidMode,
    CycleTheme,
    OpenSettings,
    TriggerIndexScan,
    RebuildIndex,
    RefreshDaemon,
}

pub struct PaletteCommandEntry {
    pub id: PaletteCommandId,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub keywords: &'static str,
}

pub const PALETTE_COMMANDS: &[PaletteCommandEntry] = &[
    PaletteCommandEntry {
        id: PaletteCommandId::QuickOpen,
        label: "快速打开笔记或标题",
        shortcut: "Ctrl+P / Ctrl+K",
        keywords: "quick open file note jump search 快速打开 跳转 搜索",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::GlobalSearch,
        label: "全库全文搜索",
        shortcut: "Ctrl+Shift+F",
        keywords: "search find fts 全库 搜索 检索",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NewNote,
        label: "新建 Markdown 笔记",
        shortcut: "Ctrl+N",
        keywords: "new note create 新建 笔记",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NewTab,
        label: "新建空白标签页",
        shortcut: "Ctrl+T",
        keywords: "new tab open 新建 空白 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CloseTab,
        label: "关闭当前标签页",
        shortcut: "Ctrl+W",
        keywords: "close tab 关闭 当前 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CloseOtherTabs,
        label: "关闭其他标签页",
        shortcut: "",
        keywords: "close other tabs 关闭 其他 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::TogglePinTab,
        label: "锁定 / 取消锁定当前标签页",
        shortcut: "",
        keywords: "pin unpin lock tab 锁定 固定 取消锁定 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NextTab,
        label: "切换到下一个标签页",
        shortcut: "Ctrl+Tab",
        keywords: "next tab switch 下一个 切换 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::PrevTab,
        label: "切换到上一个标签页",
        shortcut: "Ctrl+Shift+Tab",
        keywords: "prev previous tab switch 上一个 切换 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::SaveNote,
        label: "保存当前笔记",
        shortcut: "Ctrl+S",
        keywords: "save write 保存",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenVault,
        label: "打开笔记目录",
        shortcut: "Ctrl+O",
        keywords: "open vault folder directory 打开 目录 笔记库",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleSidebar,
        label: "切换侧栏",
        shortcut: "Ctrl+B",
        keywords: "sidebar toggle files tags 侧栏 导航",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleInspector,
        label: "切换大纲 / 反链面板",
        shortcut: "Ctrl+Shift+O",
        keywords: "inspector outline backlinks 大纲 反链 右侧",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleGraph,
        label: "打开 / 切换关系图谱",
        shortcut: "Ctrl+G",
        keywords: "graph network relation links 关系 图谱 网络 链接",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ModeSource,
        label: "视图：源码",
        shortcut: "",
        keywords: "source edit mode 源码 编辑",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ModeSplit,
        label: "视图：分栏",
        shortcut: "Ctrl+Shift+V",
        keywords: "split preview mode 分栏 预览",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ModePreview,
        label: "视图：预览",
        shortcut: "",
        keywords: "preview readonly markdown 预览 只读",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleMermaidMode,
        label: "切换 Mermaid 图表 / 源码显示",
        shortcut: "",
        keywords: "mermaid diagram source chart code 图表 源码 流程图 时序图 切换",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CycleTheme,
        label: "切换主题",
        shortcut: "",
        keywords: "theme light dark system 主题 深色 浅色",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenSettings,
        label: "打开管理面板 / 软件设置",
        shortcut: "Ctrl+,",
        keywords: "settings config preferences options management 管理面板 设置 偏好 配置 诊断",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::TriggerIndexScan,
        label: "增量扫描当前库",
        shortcut: "",
        keywords: "index scan rescan 增量 扫描 索引",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::RebuildIndex,
        label: "重建索引",
        shortcut: "",
        keywords: "index rebuild fts 重建 索引",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::RefreshDaemon,
        label: "重新连接后台服务",
        shortcut: "",
        keywords: "daemon status reconnect 后台 状态 重连",
    },
];

pub fn filter_palette_commands(query: &str) -> Vec<&'static PaletteCommandEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return PALETTE_COMMANDS.iter().collect();
    }
    let parts: Vec<&str> = q.split_whitespace().collect();
    PALETTE_COMMANDS
        .iter()
        .filter(|cmd| {
            let hay = format!("{} {} {}", cmd.label, cmd.shortcut, cmd.keywords).to_lowercase();
            parts.iter().all(|part| hay.contains(part))
        })
        .collect()
}

impl WeftleafApp {
    pub(crate) fn execute_palette_command(
        &mut self,
        cmd: PaletteCommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_overlay = None;
        match cmd {
            PaletteCommandId::QuickOpen => self.open_quick_open(window, cx),
            PaletteCommandId::GlobalSearch => self.open_global_search(None, window, cx),
            PaletteCommandId::NewNote => self.create_untitled_note(window, cx),
            PaletteCommandId::NewTab => self.request_new_empty_tab(window, cx),
            PaletteCommandId::CloseTab => self.request_close_active_tab(window, cx),
            PaletteCommandId::CloseOtherTabs => {
                if let Some(active_id) = self.tabs.active_id() {
                    self.request_close_other_tabs(active_id, window, cx);
                }
            }
            PaletteCommandId::TogglePinTab => {
                if let Some(active_id) = self.tabs.active_id() {
                    self.toggle_pin_tab(active_id, cx);
                }
            }
            PaletteCommandId::NextTab => self.cycle_tab(1, window, cx),
            PaletteCommandId::PrevTab => self.cycle_tab(-1, window, cx),
            PaletteCommandId::SaveNote => self.save_active_document(false, window, cx),
            PaletteCommandId::OpenVault => self.prompt_open_vault(window, cx),
            PaletteCommandId::ToggleSidebar => self.toggle_sidebar(cx),
            PaletteCommandId::ToggleInspector => self.toggle_inspector(cx),
            PaletteCommandId::ToggleGraph => self.toggle_graph_view(window, cx),
            PaletteCommandId::ModeSource => self.set_view_mode(ViewMode::Source, window, cx),
            PaletteCommandId::ModeSplit => self.set_view_mode(ViewMode::Split, window, cx),
            PaletteCommandId::ModePreview => self.set_view_mode(ViewMode::Preview, window, cx),
            PaletteCommandId::ToggleMermaidMode => {
                self.set_mermaid_preview_mode(self.mermaid_preview_mode.toggle(), cx);
            }
            PaletteCommandId::CycleTheme => self.cycle_theme(window, cx),
            PaletteCommandId::OpenSettings => self.open_settings_panel(window, cx),
            PaletteCommandId::TriggerIndexScan => self.trigger_active_vault_scan(window, cx),
            PaletteCommandId::RebuildIndex => self.rebuild_active_vault_index(window, cx),
            PaletteCommandId::RefreshDaemon => self.refresh_daemon_status(cx),
        }
    }

    pub(crate) fn render_inspector_panel(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = self.palette;
        let headings = self
            .current_parsed_markdown(cx)
            .map(|parsed| parsed.headings.clone())
            .unwrap_or_default();
        let meta = self.note_metadata.clone();
        let backlink_count = meta.as_ref().map(|m| m.backlinks.len()).unwrap_or(0);
        let clear = p.hover_bg.opacity(0.0);

        let tab_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .pb(px(10.0))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                Segmented::new("insp-tabs", p)
                    .compact()
                    .selected(Some(match self.inspector_tab {
                        InspectorTab::Outline => 0,
                        InspectorTab::Backlinks => 1,
                    }))
                    .item(
                        format!("大纲 {}", headings.len()),
                        cx.listener(|view, _, _, cx| {
                            view.inspector_tab = InspectorTab::Outline;
                            cx.notify();
                        }),
                    )
                    .item(
                        format!("反链 {backlink_count}"),
                        cx.listener(|view, _, _, cx| {
                            view.inspector_tab = InspectorTab::Backlinks;
                            cx.notify();
                        }),
                    ),
            )
            .child(
                compact_icon_button("insp-close", WeftleafIcon::Close, "关闭面板").on_click(
                    cx.listener(|view, _, _, cx| {
                        view.inspector_open = false;
                        cx.notify();
                    }),
                ),
            );

        let mut content = div()
            .id("inspector-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(4.0))
            .overflow_y_scroll();

        match self.inspector_tab {
            InspectorTab::Outline => {
                if headings.is_empty() {
                    content = content.child(
                        div()
                            .py(px(8.0))
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("暂无标题，用 # 开头的行会出现在这里"),
                    );
                } else {
                    for (idx, h) in headings.into_iter().enumerate() {
                        let indent = (h.level.saturating_sub(1) as f32) * 10.0;
                        let target_line = h.range.start_line;
                        content = content.child(HoverFill::new(
                            ("outline-h-fill", idx),
                            div()
                                .id(("outline-h", idx))
                                .pl(px(8.0 + indent))
                                .pr(px(8.0))
                                .py(px(5.0))
                                .rounded(radius::SM)
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .text_size(px(12.5))
                                .text_color(p.text_primary)
                                .cursor_pointer()
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.jump_editor_to_line(target_line, window, cx);
                                }))
                                .child(div().flex_1().min_w_0().child(h.text))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(p.text_secondary)
                                        .child(format!("L{target_line}")),
                                ),
                            clear,
                            p.hover_bg,
                        ));
                    }
                }
            }
            InspectorTab::Backlinks => {
                if self.metadata_loading {
                    content = content.child(
                        div()
                            .py(px(8.0))
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("正在查询反链与出链…"),
                    );
                } else if let Some(meta) = meta {
                    content = content.child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child(format!("反向链接 ({})", meta.backlinks.len())),
                    );
                    if meta.backlinks.is_empty() {
                        content = content.child(
                            div()
                                .pb(px(8.0))
                                .text_size(px(12.0))
                                .text_color(p.text_secondary)
                                .child("暂无其他笔记链接到当前文档"),
                        );
                    } else {
                        for (idx, bl) in meta.backlinks.into_iter().enumerate() {
                            let sid = bl.source_id;
                            let rev = bl.source_revision.clone();
                            let range = bl.range;
                            let heading_hint = bl.heading_path.last().cloned();
                            let title_disp = bl.source_title.clone();
                            let path_disp = bl.source_relative_path.clone();
                            let snippet_disp = bl.snippet.clone();
                            content = content.child(HoverFill::new(
                                ("backlink-item-fill", idx),
                                div()
                                    .id(("backlink-item", idx))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .px(px(10.0))
                                    .py(px(9.0))
                                    .rounded(radius::MD)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.verify_and_open_indexed_location(
                                            sid,
                                            rev.clone(),
                                            range,
                                            heading_hint.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .justify_between()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(title_disp)
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(p.text_secondary)
                                                    .child(format!("L{}", range.start_line)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(p.text_secondary)
                                            .child(path_disp),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_primary)
                                            .child(snippet_disp),
                                    ),
                                p.surface,
                                p.hover_bg,
                            ));
                        }
                    }

                    // Outgoing links summary (surfaces ambiguous & unresolved links explicitly!)
                    content = content.child(
                        div()
                            .pt(px(10.0))
                            .border_t_1()
                            .border_color(p.border_subtle)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child(format!("本文出链 ({})", meta.outgoing_links.len())),
                    );
                    for (idx, out) in meta.outgoing_links.into_iter().enumerate() {
                        let (badge, badge_color) = match out.status {
                            LinkResolutionStatus::Resolved => ("已解析", p.status_ok),
                            LinkResolutionStatus::Ambiguous => ("歧义", p.status_warn),
                            LinkResolutionStatus::Unresolved => ("未创建", p.status_warn),
                            LinkResolutionStatus::External => ("外链", p.accent),
                            LinkResolutionStatus::Blocked => ("已拦截", p.status_err),
                        };
                        let raw_t = out.link.raw_target.clone();
                        let kind = out.link.kind;
                        content = content.child(HoverFill::new(
                            ("outlink-item-fill", idx),
                            div()
                                .id(("outlink-item", idx))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(radius::SM)
                                .cursor_pointer()
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.activate_link(kind, raw_t.clone(), window, cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.0))
                                        .text_color(p.text_primary)
                                        .child(out.link.raw_target),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(badge_color)
                                        .child(badge),
                                ),
                            clear,
                            p.hover_bg,
                        ));
                    }
                } else {
                    content = content.child(
                        div()
                            .py(px(8.0))
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("索引完成后将在这里显示反链"),
                    );
                }
            }
        }

        div()
            .flex()
            .flex_col()
            .w(px(264.0))
            .h_full()
            .bg(p.sidebar_bg)
            .border_l_1()
            .border_color(p.border)
            .p(px(12.0))
            .gap(px(10.0))
            .child(tab_bar)
            .child(content)
    }

    pub(crate) fn render_active_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let overlay = self.active_overlay.as_ref()?;
        let p = self.palette;

        let is_centered_modal = matches!(overlay, ActiveOverlay::Settings);
        // Re-key the entrance per overlay kind so switching surfaces replays it.
        let enter_key: &'static str = match overlay {
            ActiveOverlay::QuickOpen => "overlay-enter-quick-open",
            ActiveOverlay::GlobalSearch => "overlay-enter-search",
            ActiveOverlay::CommandPalette => "overlay-enter-palette",
            ActiveOverlay::Settings => "overlay-enter-settings",
            ActiveOverlay::AmbiguousLink { .. } => "overlay-enter-ambiguous",
            ActiveOverlay::UnresolvedLink { .. } => "overlay-enter-unresolved",
        };
        let card = match overlay {
            ActiveOverlay::QuickOpen => self.render_quick_open_card(p, cx),
            ActiveOverlay::GlobalSearch => self.render_global_search_card(p, cx),
            ActiveOverlay::CommandPalette => self.render_command_palette_card(p, cx),
            ActiveOverlay::Settings => self.render_settings_modal_card(p, cx),
            ActiveOverlay::AmbiguousLink {
                raw_target,
                candidates,
            } => self.render_ambiguous_link_card(raw_target, candidates, p, cx),
            ActiveOverlay::UnresolvedLink {
                raw_target,
                suggested_path,
            } => self.render_unresolved_link_card(raw_target, suggested_path, p, cx),
        };

        let scrim_alpha = if is_centered_modal { 0.32 } else { 0.24 };
        // The dialog rises a little further than the top-anchored popovers.
        let rise = if is_centered_modal { 14.0 } else { 8.0 };

        Some(
            div()
                .id("weftleaf-overlay-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_active_overlay(window, cx);
                }))
                // Dimmed scrim fades in underneath the content layer.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(gpui_kit::hsla(0.0, 0.0, 0.0, scrim_alpha))
                        .with_animation(
                            (gpui_kit::ElementId::from(enter_key), "scrim"),
                            motion::enter(),
                            move |el, t| el.bg(gpui_kit::hsla(0.0, 0.0, 0.0, scrim_alpha * t)),
                        ),
                )
                // Content layer keeps the original centring, then floats up into place.
                .child(
                    div()
                        .relative()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .when(is_centered_modal, |el| el.justify_center().py(px(28.0)))
                        .when(!is_centered_modal, |el| el.pt(px(56.0)))
                        .px(px(20.0))
                        .child(card)
                        .with_animation(
                            (gpui_kit::ElementId::from(enter_key), "card"),
                            motion::enter(),
                            move |el, t| el.opacity(t).top(px(rise * (1.0 - t))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_quick_open_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut list = div()
            .id("quick-open-list")
            .flex()
            .flex_col()
            .max_h(px(400.0))
            .gap(px(3.0))
            .overflow_y_scroll();

        if self.quick_open_loading {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(12.5))
                    .text_color(p.text_secondary)
                    .child("正在检索笔记与标题…"),
            );
        } else if self.quick_open_items.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(12.5))
                    .text_color(p.text_secondary)
                    .child("未找到匹配的笔记或标题"),
            );
        } else {
            let selected_idx = self
                .quick_open_selected
                .min(self.quick_open_items.len().saturating_sub(1));
            for (idx, item) in self.quick_open_items.iter().enumerate() {
                let rel = item.relative_path.clone();
                let line = item.matched_line;
                let heading_note = item
                    .matched_heading
                    .as_ref()
                    .map(|h| format!("  # {h} (L{})", line.unwrap_or(1)))
                    .unwrap_or_default();
                let tags_str = if item.tags.is_empty() {
                    String::new()
                } else {
                    format!("  #{}", item.tags.join(" #"))
                };

                list = list.child(HoverFill::new(
                    ("qo-item-fill", idx),
                    div()
                        .id(("qo-item", idx))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.active_overlay = None;
                            view.request_open_document_at_line(rel.clone(), line, true, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(format!("{}{}", item.title, heading_note)),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_secondary)
                                .child(format!("{}{}", item.relative_path, tags_str)),
                        ),
                    if idx == selected_idx {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        div()
            .id("quick-open-card")
            .w(px(600.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if view.quick_open_input.read(cx).is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta {
                    view.quick_open_selected = step_selection_index(
                        view.quick_open_selected,
                        view.quick_open_items.len(),
                        delta,
                    );
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("快速打开"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child("↑↓ 选择 · Enter 打开"),
                            ),
                    )
                    .child(
                        Button::new("qo-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.quick_open_input))
            .child(list)
            .into_any_element()
    }

    fn render_global_search_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut results_el = div()
            .id("global-search-results")
            .flex()
            .flex_col()
            .max_h(px(440.0))
            .gap(px(6.0))
            .overflow_y_scroll();

        if self.search_loading && self.search_hits.is_empty() {
            results_el = results_el.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(12.5))
                    .text_color(p.text_secondary)
                    .child("正在执行本地 FTS5 词法检索…"),
            );
        } else if self.search_hits.is_empty() {
            results_el = results_el.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(12.5))
                    .text_color(p.text_secondary)
                    .child(
                        "输入中文词、英文词或代码符号（如 SourceRevision / 笺织 / C++）开始检索",
                    ),
            );
        } else {
            let selected_idx = self
                .search_selected
                .min(self.search_hits.len().saturating_sub(1));
            for (idx, hit) in self.search_hits.iter().enumerate() {
                results_el = results_el.child(self.render_search_hit_row(
                    idx,
                    hit,
                    idx == selected_idx,
                    p,
                    cx,
                ));
            }
            if let Some(cursor) = self.search_next_cursor.clone() {
                results_el = results_el.child(
                    div().pt(px(4.0)).child(
                        Button::new("search-load-more")
                            .outline()
                            .compact()
                            .label("加载更多结果")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.run_global_search(Some(cursor.clone()), window, cx);
                            })),
                    ),
                );
            }
        }

        let summary_line = if let Some(generation) = self.search_generation {
            format!(
                "共 {} 条命中 · 索引 gen {} · 状态 {}",
                self.search_total_hits,
                generation,
                self.search_freshness
                    .map(|f| f.to_string())
                    .unwrap_or_else(|| "unknown".into())
            )
        } else {
            "本地 FTS5 + 中文单/双字 + 代码符号检索（零模型依赖）".to_string()
        };

        div()
            .id("global-search-card")
            .w(px(740.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if view.search_input.read(cx).is_composing() || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta {
                    view.search_selected =
                        step_selection_index(view.search_selected, view.search_hits.len(), delta);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("全库搜索"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child("↑↓ 选择 · Enter 打开"),
                            ),
                    )
                    .child(
                        Button::new("search-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().child(Input::new(&self.search_input)))
                    .when_some(self.search_tag_filter.clone(), |el, tag| {
                        el.child(
                            Button::new("clear-tag-filter")
                                .outline()
                                .compact()
                                .label(format!("#{tag} ×"))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.search_tag_filter = None;
                                    view.run_global_search(None, window, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .child(summary_line),
            )
            .child(results_el)
            .into_any_element()
    }

    fn render_search_hit_row(
        &self,
        idx: usize,
        hit: &SearchHit,
        is_selected: bool,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let source_id = hit.source_id;
        let revision = hit.revision.clone();
        let range = hit.range;
        let heading_hint = hit.heading_path.last().cloned();
        let heading_bread = if hit.heading_path.is_empty() {
            String::new()
        } else {
            format!(" · {}", hit.heading_path.join(" > "))
        };
        let snippet_el = render_highlighted_snippet(&hit.snippet, &hit.highlight_ranges, p);

        let row = div()
            .id(("search-hit", idx))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .px(px(12.0))
            .py(px(10.0))
            .rounded(radius::MD)
            .border_1()
            .border_color(if is_selected {
                p.accent
            } else {
                p.border_subtle
            })
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.active_overlay = None;
                view.verify_and_open_indexed_location(
                    source_id,
                    revision.clone(),
                    range,
                    heading_hint.clone(),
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
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(hit.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "L{}-L{} · {}",
                                hit.range.start_line,
                                hit.range.end_line,
                                if hit.truncated { "节选" } else { "完整块" }
                            )),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .child(format!("{}{heading_bread}", hit.relative_path)),
            )
            .child(snippet_el);
        let base_bg = if is_selected { p.selected_bg } else { p.canvas };
        HoverFill::new(("search-hit-fill", idx), row, base_bg, p.hover_bg).into_any_element()
    }

    fn render_command_palette_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let query = self.command_input.read(cx).value().to_string();
        let filtered = filter_palette_commands(&query);

        let mut list = div()
            .id("cmd-palette-list")
            .flex()
            .flex_col()
            .max_h(px(380.0))
            .gap(px(2.0))
            .overflow_y_scroll();

        let filtered_len = filtered.len();
        let selected_idx = self.command_selected.min(filtered_len.saturating_sub(1));
        if filtered.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(10.0))
                    .text_size(px(12.5))
                    .text_color(p.text_secondary)
                    .child("无匹配命令"),
            );
        } else {
            for (idx, cmd) in filtered.into_iter().enumerate() {
                let cmd_id = cmd.id;
                list = list.child(HoverFill::new(
                    ("cmd-item-fill", idx),
                    div()
                        .id(("cmd-item", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.execute_palette_command(cmd_id, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(p.text_primary)
                                .child(cmd.label),
                        )
                        .when(!cmd.shortcut.is_empty(), |el| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(radius::XS)
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child(cmd.shortcut),
                            )
                        }),
                    if idx == selected_idx {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        div()
            .id("command-palette-card")
            .w(px(560.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if view.command_input.read(cx).is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta {
                    let q = view.command_input.read(cx).value().to_string();
                    let count = filter_palette_commands(&q).len();
                    view.command_selected =
                        step_selection_index(view.command_selected, count, delta);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("命令面板"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child("↑↓ 选择 · Enter 执行"),
                            ),
                    )
                    .child(
                        Button::new("cmd-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.command_input))
            .child(list)
            .into_any_element()
    }

    fn render_ambiguous_link_card(
        &self,
        raw_target: &str,
        candidates: &[ResolvedLinkTarget],
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut list = div().flex().flex_col().gap(px(4.0));
        for (idx, cand) in candidates.iter().enumerate() {
            let rel = cand.relative_path.clone();
            let line = cand.heading_line;
            let title = cand.title.clone().unwrap_or_else(|| rel.clone());
            list = list.child(HoverFill::new(
                ("ambig-cand-fill", idx),
                div()
                    .id(("ambig-cand", idx))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .border_1()
                    .border_color(p.border_subtle)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.active_overlay = None;
                        view.request_open_document_at_line(rel.clone(), line, true, window, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(cand.relative_path.clone()),
                    ),
                p.canvas,
                p.hover_bg,
            ));
        }

        div()
            .id("ambig-link-card")
            .w(px(520.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.status_warn_border)
            .shadow(elevation::floating(&p))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.status_warn)
                    .child(format!("存在多个同名候选：[[{raw_target}]]")),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child("Weftleaf 不会随机选择同名笔记，请明确选择目标路径："),
            )
            .child(list)
            .child(
                div().flex().flex_row().justify_end().child(
                    Button::new("ambig-cancel")
                        .ghost()
                        .compact()
                        .label("取消")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_active_overlay(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_unresolved_link_card(
        &self,
        raw_target: &str,
        suggested_path: &str,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let create_path = suggested_path.to_string();
        div()
            .id("unresolved-link-card")
            .w(px(480.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(format!("目标笔记尚未存在：[[{raw_target}]]")),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!("是否立即在当前库中创建 `{suggested_path}`？")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("create-unresolved-note")
                            .primary()
                            .compact()
                            .label("创建并打开")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.active_overlay = None;
                                view.create_and_open_note_at_path(create_path.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("cancel-unresolved-note")
                            .ghost()
                            .compact()
                            .label("取消")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// Steps a keyboard selection index within `0..len`, wrapping around the ends.
pub(crate) fn step_selection_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let clamped = current.min(len - 1) as isize;
    let len_i = len as isize;
    (clamped + delta).rem_euclid(len_i) as usize
}

/// Returns `true` when pressing Enter in Global Search should open the currently
/// highlighted hit instead of re-running the search query.
pub(crate) fn should_open_selected_search_hit(
    current_query: &str,
    current_tag_filter: Option<&str>,
    last_query: &str,
    last_tag_filter: Option<&str>,
    loading: bool,
    has_hits: bool,
) -> bool {
    !loading && has_hits && current_query == last_query && current_tag_filter == last_tag_filter
}

/// Renders original-text search snippet with verified UTF-8 byte highlight spans (spec section 12.2).
fn render_highlighted_snippet(
    snippet: &str,
    highlights: &[(usize, usize)],
    p: WeftleafPalette,
) -> gpui_kit::AnyElement {
    let clean = snippet.replace('\n', " ");
    if highlights.is_empty() {
        return div()
            .text_size(px(12.0))
            .text_color(p.text_primary)
            .child(clean)
            .into_any_element();
    }

    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .text_size(px(12.0))
        .text_color(p.text_primary);
    let mut cursor = 0usize;
    for &(s, e) in highlights {
        let s = s.min(clean.len());
        let e = e.min(clean.len()).max(s);
        if !clean.is_char_boundary(s) || !clean.is_char_boundary(e) || s < cursor {
            continue;
        }
        if s > cursor {
            row = row.child(clean[cursor..s].to_string());
        }
        if e > s {
            row = row.child(
                div()
                    .px(px(2.0))
                    .rounded(radius::XS)
                    .bg(p.accent_soft)
                    .text_color(p.accent)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(clean[s..e].to_string()),
            );
        }
        cursor = e;
    }
    if cursor < clean.len() {
        row = row.child(clean[cursor..].to_string());
    }
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_selection_index_wraps_and_handles_empty() {
        assert_eq!(step_selection_index(0, 0, 1), 0);
        assert_eq!(step_selection_index(0, 0, -1), 0);
        assert_eq!(step_selection_index(0, 3, 1), 1);
        assert_eq!(step_selection_index(2, 3, 1), 0);
        assert_eq!(step_selection_index(0, 3, -1), 2);
        assert_eq!(step_selection_index(99, 3, -1), 1);
    }

    #[test]
    fn should_open_selected_search_hit_requires_fresh_non_empty_results() {
        assert!(should_open_selected_search_hit(
            "rust", None, "rust", None, false, true
        ));
        assert!(!should_open_selected_search_hit(
            "rust", None, "rus", None, false, true
        ));
        assert!(!should_open_selected_search_hit(
            "rust",
            Some("dev"),
            "rust",
            None,
            false,
            true
        ));
        assert!(!should_open_selected_search_hit(
            "rust", None, "rust", None, true, true
        ));
        assert!(!should_open_selected_search_hit(
            "rust", None, "rust", None, false, false
        ));
    }

    #[test]
    fn command_palette_finds_quick_open_by_ctrl_k_and_search() {
        let by_k = filter_palette_commands("ctrl+k");
        assert!(by_k.iter().any(|c| c.id == PaletteCommandId::QuickOpen));
        let by_search = filter_palette_commands("搜索");
        assert!(
            by_search
                .iter()
                .any(|c| c.id == PaletteCommandId::QuickOpen)
        );
        assert!(
            by_search
                .iter()
                .any(|c| c.id == PaletteCommandId::GlobalSearch)
        );
    }
}
