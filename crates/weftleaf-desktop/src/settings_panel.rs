//! Modal Management & Settings Panel (`管理面板`), opened from the bottom of the
//! left sidebar rail, `Ctrl+,`, or the Command Palette.
//!
//! Organized as a two-tier hierarchy (`SettingsCategory` → `SettingsSection` →
//! focused card groups) so settings, diagnostics, and shortcuts stay scannable
//! instead of crowding into monolithic pages.
//!
//! Every control maps directly to real persisted `UserConfig` fields or live
//! `weftleafd` IPC actions — no placeholder toggles or mocked metrics.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, AnyElement, ClipboardItem, Context, Div, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use weftleaf_core::{
    EDITOR_FONT_SIZE_MAX, EDITOR_FONT_SIZE_MIN, IndexState, PREVIEW_FONT_SIZE_MAX,
    PREVIEW_FONT_SIZE_MIN, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN,
};
use weftleaf_markdown::MarkdownTheme;

use crate::icons::{
    WeftleafIcon, compact_icon_button, icon_size, labeled_icon_button, sized_icon,
    status_bar_icon_button,
};
use crate::theme::{ThemePreference, ThemePreset, WeftleafPalette, radius};
use crate::ui::{HoverFill, Segmented, SpringHighlight, elevation, mix, motion};
use crate::view_models::{SettingsCategory, SettingsSection, ViewMode};
use crate::views::{WeftleafApp, app_logo, kbd_hint};

struct ShortcutGroup {
    title: &'static str,
    subtitle: &'static str,
    items: &'static [(&'static str, &'static str)],
}

const SHORTCUT_GROUPS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: "全局与导航",
        subtitle: "快速跳转、搜索与面板切换",
        items: &[
            ("Ctrl + ,", "打开 / 关闭管理面板"),
            ("Ctrl + P / K", "快速打开笔记或标题"),
            ("Ctrl + Shift + F", "全库全文搜索"),
            ("Ctrl + Shift + P", "命令面板"),
            ("Alt + ← / →", "导航历史后退 / 前进"),
            ("Ctrl + T", "新建空白标签页"),
            ("Ctrl + W", "关闭当前标签页"),
            ("Ctrl + Tab / Shift + Tab", "切换下一个 / 上一个标签页"),
            ("Esc", "关闭当前浮层或面板"),
        ],
    },
    ShortcutGroup {
        title: "笔记与文件",
        subtitle: "新建、保存与切换本地笔记目录",
        items: &[
            ("Ctrl + N", "新建 Markdown 笔记"),
            ("Ctrl + S", "保存当前笔记"),
            ("Ctrl + O", "打开 / 切换笔记目录"),
        ],
    },
    ShortcutGroup {
        title: "视图与布局",
        subtitle: "切换工作区视图模式与辅助面板",
        items: &[
            ("Ctrl + B", "折叠 / 展开左侧栏"),
            ("Ctrl + Shift + V", "切换 源码 / 分栏 / 预览 视图"),
            ("Ctrl + Shift + O", "切换右侧大纲与反链栏"),
            ("Ctrl + G", "打开 / 切换关系图谱"),
        ],
    },
    ShortcutGroup {
        title: "编辑器原生",
        subtitle: "在源码编辑区获得焦点时生效",
        items: &[
            ("Ctrl + F", "当前文档内查找（编辑器原生）"),
            ("Ctrl + Z / Y", "撤销 / 重做（编辑器原生）"),
        ],
    },
];

impl WeftleafApp {
    pub(crate) fn render_settings_modal_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let section = self.settings_section;
        let category = section.category();
        // GPUI's `overflow_hidden()` clips to a rectangular mask rather than a
        // rounded rect, so child panes sitting flush against the modal's 1px
        // outer border must carry the matching concentric inner corner radii.
        let inner_radius = radius::XL - px(1.0);

        let nav_column = self.render_settings_nav(section, inner_radius, p, cx);
        let content_body = match section {
            SettingsSection::Appearance => self.render_settings_appearance(p, cx),
            SettingsSection::Workspace => self.render_settings_workspace(p, cx),
            SettingsSection::Editor => self.render_settings_editor(p, cx),
            SettingsSection::Preview => self.render_settings_preview(p, cx),
            SettingsSection::Files => self.render_settings_files(p, cx),
            SettingsSection::Index => self.render_settings_index(p, cx),
            SettingsSection::Service => self.render_settings_service(p, cx),
            SettingsSection::Shortcuts => self.render_settings_shortcuts(p),
            SettingsSection::About => self.render_settings_about(p, cx),
        };

        let content_header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_start()
            .justify_between()
            .gap(px(12.0))
            .px(px(32.0))
            .pt(px(22.0))
            .pb(px(16.0))
            .rounded_tr(inner_radius)
            .bg(p.canvas)
            .border_b_1()
            .border_color(p.border_subtle.opacity(0.65))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.accent)
                                    .child(category.label()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary.opacity(0.55))
                                    .child("/"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child(section.label()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text_primary)
                            .child(section.label()),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.text_secondary)
                            .child(section.description()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .pt(px(2.0))
                    .child(kbd_hint("Esc", p))
                    .child(
                        compact_icon_button(
                            "settings-close-btn",
                            WeftleafIcon::Close,
                            "关闭管理面板 (Esc)",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_active_overlay(window, cx);
                        })),
                    ),
            );

        let content_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .rounded_r(inner_radius)
            .bg(p.canvas)
            .child(content_header)
            .child(
                div()
                    .id("settings-content-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(32.0))
                    .pt(px(20.0))
                    .pb(px(32.0))
                    .gap(px(22.0))
                    // Each section glides in when it replaces the previous one.
                    .child(div().relative().child(content_body).with_animation(
                        ("settings-section-enter", section as usize),
                        motion::swap(),
                        |el, t| el.opacity(t).top(px(6.0 * (1.0 - t))),
                    )),
            );

        div()
            .id("settings-modal-card")
            .w(px(900.0))
            .max_w_full()
            .h(px(640.0))
            .max_h_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(nav_column)
            .child(content_column)
            .into_any_element()
    }

    fn render_settings_nav(
        &self,
        active: SettingsSection,
        inner_radius: gpui_kit::Pixels,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let daemon_dot_color = if self.daemon_error.is_some() {
            p.status_err
        } else if self.daemon_status.is_none() {
            p.status_warn
        } else {
            p.status_ok
        };
        let daemon_short = if self.daemon_error.is_some() {
            "后台服务已断开"
        } else if self.daemon_status.is_none() {
            "正在连接后台…"
        } else {
            "后台服务运行中"
        };

        let highlight_offset_y = nav_item_offset_y(active);
        let mut nav_children: Vec<AnyElement> = Vec::new();
        nav_children.push(
            SpringHighlight::new(
                "settings-nav-highlight",
                highlight_offset_y,
                NAV_ROW_HEIGHT,
                p.selected_bg,
            )
            .into_any_element(),
        );

        for (group_idx, &category) in SettingsCategory::ALL.iter().enumerate() {
            if group_idx > 0 {
                nav_children.push(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(NAV_GROUP_TOP_GAP))
                        .px(px(10.0))
                        .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                        .into_any_element(),
                );
            }

            nav_children.push(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(NAV_GROUP_HEADER_HEIGHT))
                    .px(px(10.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary.opacity(0.82))
                    .child(category.label())
                    .into_any_element(),
            );

            for (row_idx, &sec) in category.sections().iter().enumerate() {
                if row_idx > 0 {
                    nav_children.push(div().flex_none().h(px(NAV_ROW_GAP)).into_any_element());
                }

                let selected = sec == active;
                let icon = section_icon(sec);
                let icon_color = if selected { p.icon_active } else { p.icon };
                let text_color = if selected {
                    p.text_primary
                } else {
                    p.text_secondary
                };
                let clear = p.hover_bg.opacity(0.0);

                let row = div()
                    .id(("settings-nav", sec as usize))
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(NAV_ROW_HEIGHT))
                    .px(px(10.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .when(selected, |el| el.font_weight(FontWeight::MEDIUM))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.settings_section = sec;
                        view.settings_reset_confirm = false;
                        match sec {
                            SettingsSection::Index => {
                                if view.vault.is_some() {
                                    view.refresh_daemon_status(cx);
                                }
                            }
                            SettingsSection::Service => {
                                if view.diagnostics_report.is_none() && !view.diagnostics_loading {
                                    view.refresh_diagnostics(cx);
                                }
                                if view.vault.is_some() {
                                    view.refresh_daemon_status(cx);
                                }
                            }
                            _ => {}
                        }
                        let _ = window;
                        cx.notify();
                    }))
                    .child(sized_icon(icon, icon_size::LIST).text_color(icon_color))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(text_color)
                            .child(sec.label()),
                    );
                // The selected row's fill is the sliding highlight underneath.
                let hover = if selected { clear } else { p.hover_bg };
                nav_children.push(
                    HoverFill::new(("settings-nav-fill", sec as usize), row, clear, hover)
                        .into_any_element(),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(212.0))
            .h_full()
            .rounded_l(inner_radius)
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(3.0))
                    .px(px(18.0))
                    .pt(px(18.0))
                    .pb(px(14.0))
                    .border_b_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                sized_icon(WeftleafIcon::Settings, icon_size::INLINE)
                                    .text_color(p.accent),
                            )
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("管理面板"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child("软件设置与运行状态"),
                    ),
            )
            .child(
                div()
                    .id("settings-nav-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(10.0))
                    .py(px(10.0))
                    .child(div().relative().flex().flex_col().children(nav_children)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(4.0))
                    .px(px(18.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .child(div().size(px(7.0)).rounded_full().bg(daemon_dot_color))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_secondary)
                                    .child(daemon_short),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!("笺织 v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
    }

    fn render_settings_appearance(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let current_theme = self.theme_pref;
        let current_preset = self.theme_preset;
        let ui_font = cfg.ui_font_size;
        let default_ui_font = 14.0_f32;
        let is_default_font = (ui_font - default_ui_font).abs() < 0.05;

        let theme_mode_control = segmented(
            "set-theme",
            p,
            ThemePreference::ALL.iter().copied().map(|pref| {
                (
                    pref.label(),
                    pref == current_theme,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.set_theme_preference(pref, window, cx);
                    })),
                )
            }),
        );

        let theme_grid =
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .children(ThemePreset::ALL.chunks(2).map(|pair| {
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .children(pair.iter().copied().map(|preset| {
                            render_theme_preset_card(preset, preset == current_preset, p, cx)
                        }))
                }));

        let theme_section = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("主题"),
                    )
                    .child(theme_mode_control),
            )
            .when(self.theme_override.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(radius::MD)
                        .bg(p.accent_soft)
                        .border_1()
                        .border_color(p.accent.opacity(0.28))
                        .text_size(px(11.5))
                        .text_color(p.text_primary)
                        .child("当前窗口通过启动参数临时覆盖了颜色模式；点击任意模式将立即切换并保存至 config.toml。"),
                )
            })
            .child(theme_grid);

        let ui_font_stepper = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(stepper_control(
                "ui-font",
                format!("{ui_font:.0} px"),
                ui_font <= UI_FONT_SIZE_MIN,
                ui_font >= UI_FONT_SIZE_MAX,
                p,
                cx.listener(|view, _, window, cx| {
                    view.user_config.ui_font_size =
                        (view.user_config.ui_font_size - 1.0).max(UI_FONT_SIZE_MIN);
                    view.apply_runtime_preferences(window, cx);
                }),
                cx.listener(|view, _, window, cx| {
                    view.user_config.ui_font_size =
                        (view.user_config.ui_font_size + 1.0).min(UI_FONT_SIZE_MAX);
                    view.apply_runtime_preferences(window, cx);
                }),
            ))
            .child(
                Button::new("ui-font-reset")
                    .small()
                    .ghost()
                    .label("重置")
                    .disabled(is_default_font)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.user_config.ui_font_size = default_ui_font;
                        view.apply_runtime_preferences(window, cx);
                    })),
            );

        let font_presets: &[(&str, f32)] = &[("小", 12.0), ("默认", 14.0), ("大", 16.0)];
        let ui_font_preset_control = segmented(
            "set-ui-font-preset",
            p,
            font_presets.iter().map(|&(label, size)| {
                (
                    label,
                    (ui_font - size).abs() < 0.05,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.ui_font_size = size;
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let md_theme = MarkdownTheme::for_dark(p.is_dark);
        let code_chip_size = (ui_font - 1.0).max(11.0);
        let link_chip_size = (ui_font - 0.5).max(11.0);

        let preview_box = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(16.0))
            .pt(px(2.0))
            .pb(px(16.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("预览"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .px(px(16.0))
                    .py(px(14.0))
                    .rounded(radius::MD)
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_x(px(4.0))
                            .gap_y(px(6.0))
                            .text_size(px(ui_font))
                            .text_color(p.text_primary)
                            .child("界面文字与提示在这个字号下就是这样。行内代码，比如")
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(radius::XS)
                                    .bg(md_theme.inline_code_bg)
                                    .border_1()
                                    .border_color(md_theme.inline_code_border)
                                    .font_family(md_theme.mono_font_family)
                                    .text_size(px(code_chip_size))
                                    .text_color(md_theme.inline_code_text)
                                    .child("config.toml"),
                            )
                            .child("，以及双链")
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(radius::XS)
                                    .bg(p.accent_soft)
                                    .text_size(px(link_chip_size))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.accent)
                                    .child("[[笺织指南]]"),
                            )
                            .child("是这样显示的。"),
                    ),
            )
            .into_any_element();

        let typography_section = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .px(px(2.0))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("缩放与文字"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(radius::LG)
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_subtle)
                    .shadow(elevation::raised(&p))
                    .overflow_hidden()
                    .child(setting_row(
                        "界面字号",
                        "控制侧栏、按钮与菜单的基础字号（12–16 px，默认 14 px）。",
                        ui_font_stepper,
                        p,
                        false,
                    ))
                    .child(setting_row(
                        "文字大小",
                        "快捷档位：12、14 或 16 px，编辑器与阅读预览可独立细调。",
                        ui_font_preset_control,
                        p,
                        true,
                    ))
                    .child(preview_box),
            );

        let language_section = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .px(px(2.0))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("语言"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(radius::LG)
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_subtle)
                    .shadow(elevation::raised(&p))
                    .overflow_hidden()
                    .child(setting_row(
                        "界面语言",
                        "当前内置简体中文，配置结构已预留多语言扩展。",
                        pill_badge("简体中文 (zh-CN)", p.accent_soft, p.accent),
                        p,
                        false,
                    )),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .child(theme_section)
            .child(typography_section)
            .child(language_section)
            .into_any_element()
    }

    fn render_settings_workspace(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let default_mode = ViewMode::from_config_str(&cfg.default_view_mode);

        let view_mode_control = segmented(
            "set-default-vm",
            p,
            ViewMode::ALL.iter().copied().map(|mode| {
                (
                    mode.label(),
                    mode == default_mode,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.default_view_mode = mode.as_config_str().to_string();
                        if !view.graph_open {
                            view.view_mode = mode;
                            if let Some(tab) = view.tabs.active_mut() {
                                tab.view_mode = mode;
                            }
                        }
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let sidebar_switch = Switch::new("set-sidebar-open")
            .small()
            .checked(self.sidebar_open)
            .color(p.accent)
            .accessibility_label("显示左侧文件栏")
            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                if view.sidebar_open != *checked {
                    view.toggle_sidebar(cx);
                }
            }));

        let inspector_switch = Switch::new("set-inspector-open")
            .small()
            .checked(self.inspector_open)
            .color(p.accent)
            .accessibility_label("显示右侧大纲预览栏")
            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                if view.inspector_open != *checked {
                    view.toggle_inspector(cx);
                }
            }));

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "默认视图",
                Some("打开笔记时的主工作区呈现方式"),
                p,
                vec![setting_row(
                    "默认工作区视图",
                    "选择打开笔记时的默认视图模式并同步切换当前视图",
                    view_mode_control,
                    p,
                    false,
                )],
            ))
            .child(settings_group(
                "侧栏与辅助面板",
                Some("控制导航树与文档上下文栏的可见状态"),
                p,
                vec![
                    setting_row(
                        "显示左侧文件栏",
                        "展开或折叠文件树与标签导航面板（快捷键 Ctrl+B）",
                        sidebar_switch,
                        p,
                        false,
                    ),
                    setting_row(
                        "显示右侧大纲预览栏",
                        "在打开笔记时在右侧显示文档标题大纲，支持目录折叠与点击跳转（Ctrl+Shift+O）",
                        inspector_switch,
                        p,
                        true,
                    ),
                ],
            ))
            .into_any_element()
    }

    fn render_settings_editor(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let font_size = cfg.editor_font_size;
        let line_height = cfg.editor_line_height;
        let tab_size = cfg.editor_tab_size;

        let font_stepper = stepper_control(
            "editor-font",
            format!("{font_size:.0} px"),
            font_size <= EDITOR_FONT_SIZE_MIN,
            font_size >= EDITOR_FONT_SIZE_MAX,
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.editor_font_size =
                    (view.user_config.editor_font_size - 1.0).max(EDITOR_FONT_SIZE_MIN);
                view.apply_runtime_preferences(window, cx);
            }),
            cx.listener(|view, _, window, cx| {
                view.user_config.editor_font_size =
                    (view.user_config.editor_font_size + 1.0).min(EDITOR_FONT_SIZE_MAX);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let line_heights: &[(&str, f32)] = &[
            ("1.4 紧凑", 1.4),
            ("1.6 标准", 1.6),
            ("1.8 宽松", 1.8),
            ("2.0 超宽", 2.0),
        ];
        let lh_control = segmented(
            "set-ed-lh",
            p,
            line_heights.iter().map(|(label, val)| {
                let target = *val;
                (
                    *label,
                    (line_height - target).abs() < 0.05,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.editor_line_height = target;
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let line_num_switch = Switch::new("set-ed-line-numbers")
            .small()
            .checked(cfg.editor_line_numbers)
            .color(p.accent)
            .accessibility_label("显示编辑器行号")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.editor_line_numbers = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let wrap_switch = Switch::new("set-ed-soft-wrap")
            .small()
            .checked(cfg.editor_soft_wrap)
            .color(p.accent)
            .accessibility_label("启用自动换行")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.editor_soft_wrap = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let tab_control = segmented(
            "set-ed-tab",
            p,
            [("2 空格", 2u8), ("4 空格", 4u8)]
                .into_iter()
                .map(|(label, spaces)| {
                    (
                        label,
                        tab_size == spaces,
                        Some(cx.listener(move |view, _, window, cx| {
                            view.user_config.editor_tab_size = spaces;
                            view.apply_runtime_preferences(window, cx);
                        })),
                    )
                }),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "字体与行距",
                Some("源码编辑区的基础排版密度"),
                p,
                vec![
                    setting_row(
                        "编辑器字号",
                        "源码编辑区等宽正文字号（12–26 px，默认 16 px）",
                        font_stepper,
                        p,
                        false,
                    ),
                    setting_row(
                        "编辑器行高",
                        "行间距倍率，影响源码阅读密度（默认 1.6）",
                        lh_control,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "辅助显示",
                Some("行号槽与视觉折行表现"),
                p,
                vec![
                    setting_row(
                        "显示行号",
                        "在源码编辑器左侧显示行号槽，便于跳转定位与错误排查",
                        line_num_switch,
                        p,
                        false,
                    ),
                    setting_row(
                        "长行自动换行",
                        "超出窗口宽度时自动视觉折行，不修改 Markdown 原始换行符",
                        wrap_switch,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "缩进规则",
                Some("列表与代码块的 Tab 缩进行为"),
                p,
                vec![setting_row(
                    "Tab 缩进宽度",
                    "按 Tab 键插入的空格数量，适用于列表与代码块缩进",
                    tab_control,
                    p,
                    false,
                )],
            ))
            .into_any_element()
    }

    fn render_settings_preview(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let font_size = cfg.preview_font_size;
        let line_height = cfg.preview_line_height;
        let max_width = cfg.preview_max_width;

        let font_stepper = stepper_control(
            "preview-font",
            format!("{font_size:.1} px"),
            font_size <= PREVIEW_FONT_SIZE_MIN,
            font_size >= PREVIEW_FONT_SIZE_MAX,
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.preview_font_size =
                    ((view.user_config.preview_font_size - 0.5) * 2.0).round() / 2.0;
                view.user_config.preview_font_size = view
                    .user_config
                    .preview_font_size
                    .max(PREVIEW_FONT_SIZE_MIN);
                view.apply_runtime_preferences(window, cx);
            }),
            cx.listener(|view, _, window, cx| {
                view.user_config.preview_font_size =
                    ((view.user_config.preview_font_size + 0.5) * 2.0).round() / 2.0;
                view.user_config.preview_font_size = view
                    .user_config
                    .preview_font_size
                    .min(PREVIEW_FONT_SIZE_MAX);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let preview_lhs: &[(&str, f32)] =
            &[("1.5 紧凑", 1.5), ("1.72 舒适", 1.72), ("1.9 宽松", 1.9)];
        let lh_control = segmented(
            "set-pv-lh",
            p,
            preview_lhs.iter().map(|(label, val)| {
                let target = *val;
                (
                    *label,
                    (line_height - target).abs() < 0.05,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.preview_line_height = target;
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let widths: &[(&str, f32)] = &[
            ("680px", 680.0),
            ("780px", 780.0),
            ("920px", 920.0),
            ("1200px", 1200.0),
        ];
        let width_control = segmented(
            "set-pv-width",
            p,
            widths.iter().map(|(label, val)| {
                let target = *val;
                (
                    *label,
                    (max_width - target).abs() < 10.0,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.preview_max_width = target;
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let code_ln_switch = Switch::new("set-pv-code-ln")
            .small()
            .checked(cfg.preview_code_line_numbers)
            .color(p.accent)
            .accessibility_label("预览代码块显示行号")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.preview_code_line_numbers = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let remote_images_switch = Switch::new("set-pv-remote-img")
            .small()
            .checked(cfg.preview_load_remote_images)
            .color(p.accent)
            .accessibility_label("自动加载远程图片")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.set_remote_image_autoload(*checked, window, cx);
            }));

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "正文排版",
                Some("Markdown 预览段落、标题与公式的缩放比例"),
                p,
                vec![
                    setting_row(
                        "预览正文字号",
                        "同步按比例缩放段落、标题与 LaTeX 公式字号（默认 15.5 px）",
                        font_stepper,
                        p,
                        false,
                    ),
                    setting_row(
                        "预览正文行高",
                        "调整中文与混排段落的行距舒适度（默认 1.72）",
                        lh_control,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "阅读版面与代码块",
                Some("单栏阅读栏宽与代码高亮块装饰"),
                p,
                vec![
                    setting_row(
                        "最大阅读宽度",
                        "单栏预览模式下正文内容的最大排布宽度（默认 780px）",
                        width_control,
                        p,
                        false,
                    ),
                    setting_row(
                        "代码块显示行号",
                        "在语法高亮代码块左侧显示行号列",
                        code_ln_switch,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "图片与外部资源",
                Some("本地图片始终经 daemon 授权读取；远程图片默认不联网"),
                p,
                vec![setting_row(
                    "自动加载远程图片",
                    "开启后预览会自动请求 http/https 图片（会向图片服务器暴露 IP）。关闭时可在预览中右键单独加载某张图片",
                    remote_images_switch,
                    p,
                    false,
                )],
            ))
            .into_any_element()
    }

    fn render_settings_files(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let auto_save_delay = cfg.auto_save_delay_ms;
        let sync_filename = cfg.sync_filename_with_title;
        let recovery_enabled = cfg.recovery_drafts_enabled;

        let auto_save_badge = pill_badge("实时自动保存已开启", p.accent_soft, p.accent);

        let delays: &[(&str, u64)] = &[
            ("200 ms", 200),
            ("500 ms", 500),
            ("1 秒", 1000),
            ("3 秒", 3000),
        ];
        let delay_control = segmented(
            "set-auto-save-delay",
            p,
            delays.iter().map(|(label, ms)| {
                let target = *ms;
                (
                    *label,
                    auto_save_delay == target,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.auto_save_delay_ms = target;
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let sync_filename_switch = Switch::new("set-sync-filename-with-title")
            .small()
            .checked(sync_filename)
            .color(p.accent)
            .accessibility_label("文件名与主标题保持同步")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.sync_filename_with_title = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let recovery_switch = Switch::new("set-recovery-drafts")
            .small()
            .checked(recovery_enabled)
            .color(p.accent)
            .accessibility_label("启用崩溃恢复草稿")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.recovery_drafts_enabled = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let vault_desc = self
            .vault
            .as_ref()
            .map(|v| format!("{} — {}", v.display_name, v.root_path))
            .unwrap_or_else(|| "尚未打开本地 Markdown 笔记目录".to_string());
        let has_vault = self.vault.is_some();

        let vault_actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .child(
                labeled_icon_button(
                    "set-open-vault",
                    WeftleafIcon::FolderOpen,
                    "切换目录…",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_active_overlay(window, cx);
                    view.prompt_open_vault(window, cx);
                })),
            )
            .child(
                labeled_icon_button(
                    "set-refresh-tree",
                    WeftleafIcon::RefreshCw,
                    "刷新",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .disabled(!has_vault)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.refresh_file_tree(window, cx);
                })),
            );

        let recovery_badge = if self.unresolved_recoveries > 0 {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .child(pill_badge(
                    format!("{} 个待处理草稿", self.unresolved_recoveries),
                    p.status_warn_bg,
                    p.status_warn,
                ))
                .child(
                    Button::new("set-dismiss-recoveries")
                        .ghost()
                        .compact()
                        .label("清除")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.dismiss_recoveries(None, window, cx);
                        })),
                )
        } else {
            pill_badge("无未处理草稿", p.hover_bg, p.text_secondary)
        };

        let mut stack = div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "笔记库工作区",
                Some("本地 Markdown 根目录与文件树同步"),
                p,
                vec![setting_row(
                    "当前笔记目录",
                    vault_desc,
                    vault_actions,
                    p,
                    false,
                )],
            ))
            .child(settings_group(
                "实时保存",
                Some("修改即经安全写入路径自动落盘；未退出前仍可随时 Ctrl+Z / Ctrl+Y 回退与重做"),
                p,
                vec![
                    setting_row(
                        "实时自动保存",
                        "内容改动、切换笔记、失去焦点或关闭窗口时自动保存，防止意外退出丢失；输入法组合中、只读模式或外部冲突时绝不静默覆盖",
                        auto_save_badge,
                        p,
                        false,
                    ),
                    setting_row(
                        "实时保存防抖延迟",
                        "连续键入时合并短时写盘；停止输入后立即落盘",
                        delay_control,
                        p,
                        true,
                    ),
                    setting_row(
                        "文件名与主标题保持同步",
                        "保存时自动将文件名同步为文档的第一个一级标题（# 标题），重名时自动编号",
                        sync_filename_switch,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "崩溃恢复保护",
                Some("独立恢复区与派生索引严格隔离"),
                p,
                vec![
                    setting_row(
                        "崩溃恢复草稿",
                        "未保存修改在 1.5 秒防抖后写入独立恢复区（输入法组合态绝不触发）",
                        recovery_switch,
                        p,
                        false,
                    ),
                    setting_row(
                        "恢复草稿状态",
                        "派生索引重建不会删除任何持久状态或恢复草稿",
                        recovery_badge,
                        p,
                        true,
                    ),
                ],
            ));

        if !self.config_warnings.is_empty() {
            let warn_items: Vec<AnyElement> = self
                .config_warnings
                .iter()
                .enumerate()
                .map(|(idx, msg)| {
                    div()
                        .id(("cfg-warn", idx))
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .px(px(16.0))
                        .py(px(12.0))
                        .when(idx > 0, |el| el.border_t_1().border_color(p.border_subtle))
                        .child(
                            sized_icon(WeftleafIcon::TriangleAlert, icon_size::BADGE)
                                .text_color(p.status_warn),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .text_color(p.status_warn)
                                .child(msg.clone()),
                        )
                        .into_any_element()
                })
                .collect();
            stack = stack.child(settings_group(
                "配置文件提示",
                Some("加载 config.toml 时检测到的非致命提醒"),
                p,
                warn_items,
            ));
        }

        stack.into_any_element()
    }

    fn render_settings_index(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let has_vault = self.vault.is_some();
        let (idx_label, idx_bg, idx_fg, idx_detail) = match self.index_status.as_ref() {
            Some(st) => {
                let (lbl, bg, fg) = match st.state {
                    IndexState::Ready => ("就绪", p.accent_soft, p.status_ok),
                    IndexState::Indexing => ("正在索引", p.status_warn_bg, p.status_warn),
                    IndexState::Stale => ("待更新", p.status_warn_bg, p.status_warn),
                    IndexState::Unavailable => ("不可用", p.status_err_bg, p.status_err),
                };
                let detail = format!(
                    "已索引 {} 篇笔记 · generation {} · 待处理 {} 项",
                    st.indexed_sources, st.generation, st.pending_jobs
                );
                (lbl, bg, fg, detail)
            }
            None => (
                "未加载",
                p.hover_bg,
                p.text_secondary,
                "打开笔记目录后自动建立独立派生索引（index.sqlite）".to_string(),
            ),
        };

        let index_actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .child(
                labeled_icon_button(
                    "set-index-scan",
                    WeftleafIcon::RefreshCw,
                    "增量扫描",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .disabled(!has_vault || self.index_rebuilding)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.trigger_active_vault_scan(window, cx);
                })),
            )
            .child(
                labeled_icon_button(
                    "set-index-rebuild",
                    WeftleafIcon::RotateCw,
                    "重建索引",
                    icon_size::BUTTON_LABEL,
                    self.index_rebuilding,
                )
                .small()
                .ghost()
                .disabled(!has_vault || self.index_rebuilding)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.rebuild_active_vault_index(window, cx);
                })),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "索引状态概览",
                Some("全文搜索、标题、标签与反向链接均由独立派生库驱动"),
                p,
                vec![setting_row(
                    "当前索引状态",
                    idx_detail,
                    pill_badge(idx_label, idx_bg, idx_fg),
                    p,
                    false,
                )],
            ))
            .child(settings_group(
                "维护与重建",
                Some("安全刷新或全量重建 index.sqlite，不影响笔记原文与恢复草稿"),
                p,
                vec![setting_row(
                    "扫描与重建操作",
                    "重建派生索引（index.sqlite）不会删除或修改任何笔记原文与恢复草稿",
                    index_actions,
                    p,
                    false,
                )],
            ))
            .into_any_element()
    }

    fn render_settings_service(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let idle_secs = self.user_config.idle_shutdown_secs;
        let idle_options: &[(&str, u64)] = &[
            ("30 秒", 30),
            ("60 秒", 60),
            ("5 分钟", 300),
            ("不自动退出", 0),
        ];
        let idle_control = segmented(
            "set-idle-timeout",
            p,
            idle_options.iter().map(|(label, secs)| {
                let target = *secs;
                (
                    *label,
                    idle_secs == target,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.idle_shutdown_secs = target;
                        view.apply_runtime_preferences(window, cx);
                        view.refresh_daemon_status(cx);
                    })),
                )
            }),
        );

        let diag_header_actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .child(
                labeled_icon_button(
                    "set-refresh-diag",
                    WeftleafIcon::RefreshCw,
                    "刷新诊断",
                    icon_size::BUTTON_LABEL,
                    self.diagnostics_loading,
                )
                .small()
                .ghost()
                .on_click(cx.listener(|view, _, _, cx| {
                    view.refresh_daemon_status(cx);
                    view.refresh_diagnostics(cx);
                })),
            );

        let conn_status = if let Some(err) = &self.daemon_error {
            pill_badge(
                format!("已断开 ({})", err.code),
                p.status_err_bg,
                p.status_err,
            )
        } else if self.daemon_status.is_some() {
            pill_badge("已连接 weftleafd", p.accent_soft, p.status_ok)
        } else {
            pill_badge("连接中…", p.status_warn_bg, p.status_warn)
        };

        let mut runtime_rows: Vec<AnyElement> = Vec::new();
        let mut endpoint_rows: Vec<AnyElement> = Vec::new();

        if let Some(diag) = &self.diagnostics_report {
            let proc_summary = diag
                .daemon_status
                .as_ref()
                .map(|st| {
                    format!(
                        "PID {} · 运行 {} · {} 个活跃客户端 · 空闲退出 {}",
                        st.pid,
                        format_uptime(st.uptime_secs),
                        st.active_clients,
                        format_idle_secs(st.idle_shutdown_secs)
                    )
                })
                .unwrap_or_else(|| "暂无进程状态".to_string());

            let schema_summary = format!(
                "state.sqlite v{} · index.sqlite {}",
                diag.state_db_schema_version
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                diag.index_db_schema_version
                    .map(|v| format!("v{v}"))
                    .unwrap_or_else(|| "不可用".to_string())
            );

            let version_summary = format!(
                "v{} · Protocol v{} · {}/{} · {} 项能力",
                diag.app_version,
                diag.protocol_version,
                diag.platform,
                diag.arch,
                self.daemon_capabilities.len()
            );

            let warnings_text = if diag.recoverable_warnings.is_empty() {
                "无告警".to_string()
            } else {
                diag.recoverable_warnings.join("；")
            };

            runtime_rows.push(kv_row("进程与会话", proc_summary, None, p, false, cx));
            runtime_rows.push(kv_row("版本与协议", version_summary, None, p, true, cx));
            runtime_rows.push(kv_row("数据库 Schema", schema_summary, None, p, true, cx));
            runtime_rows.push(kv_row("可恢复告警", warnings_text, None, p, true, cx));

            endpoint_rows.push(kv_row(
                "Profile 目录",
                diag.profile_dir.clone(),
                Some(("copy-profile-dir", diag.profile_dir.clone(), "Profile 目录")),
                p,
                false,
                cx,
            ));
            endpoint_rows.push(kv_row(
                "IPC Named Pipe",
                diag.pipe_name.clone(),
                Some(("copy-pipe-name", diag.pipe_name.clone(), "Named Pipe 路径")),
                p,
                true,
                cx,
            ));
        } else {
            if let Some(err) = &self.diagnostics_error {
                runtime_rows.push(
                    div()
                        .px(px(16.0))
                        .py(px(12.0))
                        .text_size(px(12.0))
                        .text_color(p.status_err)
                        .child(format!("获取诊断信息失败：{} ({})", err.message, err.code))
                        .into_any_element(),
                );
            } else {
                runtime_rows.push(
                    div()
                        .px(px(16.0))
                        .py(px(12.0))
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .child("正在通过本地 IPC 获取实时运行诊断…")
                        .into_any_element(),
                );
            }

            let profile_display = self.service_client.profile_display().to_string();
            let pipe_name = self.service_client.pipe_name().to_string();
            endpoint_rows.push(kv_row(
                "Profile 目录",
                profile_display.clone(),
                Some(("copy-profile-dir", profile_display, "Profile 目录")),
                p,
                false,
                cx,
            ));
            endpoint_rows.push(kv_row(
                "IPC Named Pipe",
                pipe_name.clone(),
                Some(("copy-pipe-name", pipe_name, "Named Pipe 路径")),
                p,
                true,
                cx,
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "服务连接与策略",
                Some("单实例 weftleafd 进程状态与空闲回收策略"),
                p,
                vec![
                    setting_row(
                        "后台服务状态",
                        "桌面端与命令行统一通过本地受保护 Named Pipe 与单实例 weftleafd 通信",
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(conn_status)
                            .child(diag_header_actions),
                        p,
                        false,
                    ),
                    setting_row(
                        "无客户端空闲自动退出",
                        "所有窗口与命令行断开后等待该时长自动退出 weftleafd（默认 60 秒）",
                        idle_control,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "运行时概况",
                Some("经实时 IPC 返回的进程、协议与存储状态"),
                p,
                runtime_rows,
            ))
            .child(settings_group(
                "本地通道与目录",
                Some("配置文件、状态库与 Named Pipe 端点位置"),
                p,
                endpoint_rows,
            ))
            .into_any_element()
    }

    fn render_settings_shortcuts(&self, p: WeftleafPalette) -> AnyElement {
        let mut stack = div().flex().flex_col().gap(px(18.0));

        for group in SHORTCUT_GROUPS {
            let rows: Vec<AnyElement> = group
                .items
                .iter()
                .enumerate()
                .map(|(idx, (keys, label))| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .px(px(16.0))
                        .py(px(10.0))
                        .when(idx > 0, |el| el.border_t_1().border_color(p.border_subtle))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(p.text_primary)
                                .child(*label),
                        )
                        .child(kbd_hint(keys, p))
                        .into_any_element()
                })
                .collect();

            stack = stack.child(settings_group(group.title, Some(group.subtitle), p, rows));
        }

        stack.into_any_element()
    }

    fn render_settings_about(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let about_card = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(20.0))
            .px(px(18.0))
            .py(px(18.0))
            .child(app_logo(48.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("笺织 Weftleaf"),
                            )
                            .child(pill_badge(
                                format!("v{}", env!("CARGO_PKG_VERSION")),
                                p.accent_soft,
                                p.accent,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child(
                                "Windows 优先的本地 Markdown 笔记与 AI 上下文工具 · GPUI 原生自绘，Markdown 原文为唯一编辑事实",
                            ),
                    ),
            )
            .into_any_element();

        let reset_control: AnyElement = if self.settings_reset_confirm {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .child(
                    Button::new("set-reset-cancel")
                        .small()
                        .ghost()
                        .label("取消")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.settings_reset_confirm = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("set-reset-confirm")
                        .small()
                        .primary()
                        .label("确认恢复默认")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.reset_settings_to_defaults(window, cx);
                        })),
                )
                .into_any_element()
        } else {
            labeled_icon_button(
                "set-reset-trigger",
                WeftleafIcon::RotateCw,
                "恢复默认设置",
                icon_size::BUTTON_LABEL,
                false,
            )
            .small()
            .ghost()
            .on_click(cx.listener(|view, _, _, cx| {
                view.settings_reset_confirm = true;
                cx.notify();
            }))
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(settings_group(
                "关于笺织",
                Some("版本信息与核心设计原则"),
                p,
                vec![about_card],
            ))
            .child(settings_group(
                "配置维护",
                Some("重置外观、编辑与保存偏好，保留笔记目录与窗口尺寸"),
                p,
                vec![setting_row(
                    "恢复默认软件设置",
                    "将主题、字号、编辑器、预览与自动保存等偏好恢复为默认值，保留当前笔记目录与窗口尺寸",
                    reset_control,
                    p,
                    false,
                )],
            ))
            .into_any_element()
    }
}

fn render_theme_preset_card(
    preset: ThemePreset,
    selected: bool,
    p: WeftleafPalette,
    cx: &mut Context<WeftleafApp>,
) -> AnyElement {
    let preview = WeftleafPalette::for_preset(preset, p.is_dark);
    let selected_bg = mix(
        p.surface,
        p.accent_soft,
        if p.is_dark { 0.34 } else { 0.24 },
    );
    let hover_bg = mix(p.surface, p.hover_bg, 0.48);

    let mini_sidebar = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(68.0))
        .h_full()
        .p(px(6.0))
        .gap(px(5.0))
        .rounded(px(5.0))
        .bg(preview.sidebar_bg)
        .child(
            div()
                .flex()
                .items_center()
                .w_full()
                .h(px(11.0))
                .px(px(4.5))
                .rounded(px(3.5))
                .bg(preview.selected_bg)
                .child(
                    div()
                        .w(px(34.0))
                        .h(px(3.5))
                        .rounded_full()
                        .bg(preview.accent),
                ),
        )
        .child(
            div()
                .w(px(42.0))
                .h(px(3.5))
                .ml(px(4.0))
                .rounded_full()
                .bg(preview.text_secondary.opacity(0.34)),
        )
        .child(
            div()
                .w(px(30.0))
                .h(px(3.5))
                .ml(px(4.0))
                .rounded_full()
                .bg(preview.text_secondary.opacity(0.24)),
        )
        .child(
            div()
                .w(px(38.0))
                .h(px(3.5))
                .ml(px(4.0))
                .rounded_full()
                .bg(preview.text_secondary.opacity(0.18)),
        );

    let mini_editor = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .justify_between()
        .p(px(8.0))
        .rounded(px(5.0))
        .bg(preview.panel_bg)
        .border_1()
        .border_color(preview.border_subtle)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w(px(66.0))
                        .h(px(5.0))
                        .rounded_full()
                        .bg(preview.text_primary.opacity(0.62)),
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(118.0))
                        .h(px(3.5))
                        .rounded_full()
                        .bg(preview.text_secondary.opacity(0.32)),
                )
                .child(
                    div()
                        .w(px(82.0))
                        .h(px(3.5))
                        .rounded_full()
                        .bg(preview.text_secondary.opacity(0.22)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .w(px(26.0))
                        .h(px(7.0))
                        .rounded_full()
                        .bg(preview.accent_soft),
                )
                .child(
                    div()
                        .w(px(34.0))
                        .h(px(9.0))
                        .rounded_full()
                        .bg(preview.accent),
                ),
        );

    let mini_window = div()
        .flex()
        .flex_row()
        .w_full()
        .h(px(78.0))
        .p(px(6.0))
        .gap(px(6.0))
        .rounded(radius::SM)
        .bg(preview.window_bg)
        .border_1()
        .border_color(preview.border)
        .overflow_hidden()
        .child(mini_sidebar)
        .child(mini_editor);

    let swatches = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .size(px(9.0))
                .rounded_full()
                .bg(preview.panel_bg)
                .border_1()
                .border_color(p.border),
        )
        .child(
            div()
                .size(px(9.0))
                .rounded_full()
                .bg(preview.sidebar_bg)
                .border_1()
                .border_color(p.border),
        )
        .child(div().size(px(9.0)).rounded_full().bg(preview.accent));

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pt(px(10.0))
        .px(px(2.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .when(selected, |el| {
                            el.child(sized_icon(WeftleafIcon::Check, 13.0).text_color(p.accent))
                        })
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(preset.label()),
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(preset.tagline()),
                ),
        )
        .child(swatches);

    div()
        .id(("theme-preset-card", preset as usize))
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .rounded(radius::LG)
        .cursor_pointer()
        .shadow(elevation::raised(&p))
        .when(selected, |el| {
            el.p(px(9.0))
                .bg(selected_bg)
                .border_2()
                .border_color(p.accent)
        })
        .when(!selected, |el| {
            el.p(px(10.0))
                .bg(p.surface)
                .border_1()
                .border_color(p.border_subtle)
                .hover(move |s| s.border_color(p.border).bg(hover_bg))
        })
        .on_click(cx.listener(move |view, _, window, cx| {
            view.set_theme_preset(preset, window, cx);
        }))
        .child(mini_window)
        .child(footer)
        .into_any_element()
}

fn section_icon(sec: SettingsSection) -> WeftleafIcon {
    match sec {
        SettingsSection::Appearance => WeftleafIcon::Palette,
        SettingsSection::Workspace => WeftleafIcon::PanelLeftOpen,
        SettingsSection::Editor => WeftleafIcon::SquarePen,
        SettingsSection::Preview => WeftleafIcon::BookOpen,
        SettingsSection::Files => WeftleafIcon::Folders,
        SettingsSection::Index => WeftleafIcon::Database,
        SettingsSection::Service => WeftleafIcon::SquareTerminal,
        SettingsSection::Shortcuts => WeftleafIcon::Keyboard,
        SettingsSection::About => WeftleafIcon::Settings,
    }
}

/// Geometry of the grouped settings navigation list; [`nav_item_offset_y`]
/// derives the sliding highlight position from these exact constants.
const NAV_GROUP_HEADER_HEIGHT: f32 = 24.0;
const NAV_GROUP_TOP_GAP: f32 = 12.0;
const NAV_ROW_HEIGHT: f32 = 34.0;
const NAV_ROW_GAP: f32 = 2.0;

fn nav_item_offset_y(target: SettingsSection) -> f32 {
    let mut y = 0.0_f32;
    for (group_idx, &category) in SettingsCategory::ALL.iter().enumerate() {
        if group_idx > 0 {
            y += NAV_GROUP_TOP_GAP;
        }
        y += NAV_GROUP_HEADER_HEIGHT;
        for (row_idx, &sec) in category.sections().iter().enumerate() {
            if row_idx > 0 {
                y += NAV_ROW_GAP;
            }
            if sec == target {
                return y;
            }
            y += NAV_ROW_HEIGHT;
        }
    }
    0.0
}

/// A titled white card floating on the settings canvas, with an optional
/// secondary caption explaining the sub-zone's scope.
fn settings_group(
    title: &'static str,
    subtitle: Option<&'static str>,
    p: WeftleafPalette,
    rows: Vec<AnyElement>,
) -> Div {
    let header = div()
        .flex()
        .flex_row()
        .items_baseline()
        .justify_between()
        .gap(px(12.0))
        .px(px(4.0))
        .child(
            div()
                .flex_none()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary.opacity(0.82))
                .child(title),
        )
        .when_some(subtitle, |el, caption| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .child(caption),
            )
        });

    div().flex().flex_col().gap(px(8.0)).child(header).child(
        div()
            .flex()
            .flex_col()
            .rounded(radius::LG)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::raised(&p))
            .overflow_hidden()
            .children(rows),
    )
}

fn setting_row(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    p: WeftleafPalette,
    top_border: bool,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(20.0))
        .px(px(16.0))
        .py(px(14.0))
        .when(top_border, |el| {
            el.border_t_1().border_color(p.border_subtle)
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .child(description.into()),
                ),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

fn kv_row(
    label: &'static str,
    value: String,
    copy_spec: Option<(&'static str, String, &'static str)>,
    p: WeftleafPalette,
    top_border: bool,
    cx: &Context<WeftleafApp>,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(10.0))
        .when(top_border, |el| {
            el.border_t_1().border_color(p.border_subtle)
        })
        .child(
            div()
                .flex_none()
                .w(px(112.0))
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(p.text_primary)
                        .child(value),
                )
                .when_some(copy_spec, |el, (id, text, name)| {
                    el.child(
                        status_bar_icon_button(id, WeftleafIcon::Copy, format!("复制{name}"))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                view.info_notice = Some(format!("已复制{name}到剪贴板"));
                                cx.notify();
                            })),
                    )
                }),
        )
        .into_any_element()
}

/// Builds a sliding [`Segmented`] control from `(label, selected, on_click)`
/// options; options without a handler render as disabled.
fn segmented<L, H>(
    id: &'static str,
    p: WeftleafPalette,
    options: impl IntoIterator<Item = (L, bool, Option<H>)>,
) -> Segmented
where
    L: Into<SharedString>,
    H: Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
{
    let mut control = Segmented::new(id, p);
    let mut selected = None;
    for (ix, (label, is_selected, on_click)) in options.into_iter().enumerate() {
        if is_selected {
            selected = Some(ix);
        }
        control = match on_click {
            Some(handler) => control.item(label, handler),
            None => control.disabled_item(label),
        };
    }
    control.selected(selected)
}

fn stepper_control(
    id_prefix: &'static str,
    display_value: String,
    at_min: bool,
    at_max: bool,
    p: WeftleafPalette,
    on_dec: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    on_inc: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .p(px(2.0))
        .rounded(radius::MD)
        .bg(p.canvas)
        .border_1()
        .border_color(p.border_subtle)
        .child(
            status_bar_icon_button((id_prefix, 0usize), WeftleafIcon::Minus, "减小")
                .disabled(at_min)
                .on_click(on_dec),
        )
        .child(
            div()
                .min_w(px(52.0))
                .flex()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_primary)
                .child(display_value),
        )
        .child(
            status_bar_icon_button((id_prefix, 1usize), WeftleafIcon::Plus, "增大")
                .disabled(at_max)
                .on_click(on_inc),
        )
}

fn pill_badge(label: impl Into<SharedString>, bg: gpui_kit::Hsla, fg: gpui_kit::Hsla) -> Div {
    div()
        .flex_none()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(bg)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.into())
}

pub(crate) fn format_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins} 分钟")
        } else {
            format!("{mins} 分 {rem} 秒")
        }
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        format!("{hours} 小时 {mins} 分")
    }
}

pub(crate) fn format_idle_secs(secs: u64) -> String {
    match secs {
        0 => "已关闭".to_string(),
        s if s % 60 == 0 => format!("{} 分钟", s / 60),
        s => format!("{s} 秒"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_uptime_and_idle_timeout_human_readably() {
        assert_eq!(format_uptime(0), "0 秒");
        assert_eq!(format_uptime(45), "45 秒");
        assert_eq!(format_uptime(120), "2 分钟");
        assert_eq!(format_uptime(125), "2 分 5 秒");
        assert_eq!(format_uptime(3665), "1 小时 1 分");

        assert_eq!(format_idle_secs(0), "已关闭");
        assert_eq!(format_idle_secs(30), "30 秒");
        assert_eq!(format_idle_secs(60), "1 分钟");
        assert_eq!(format_idle_secs(300), "5 分钟");
    }

    #[test]
    fn settings_categories_partition_all_sections_consistently() {
        let mut flattened = Vec::new();
        for &cat in SettingsCategory::ALL {
            assert!(!cat.label().is_empty());
            assert!(!cat.sections().is_empty());
            for &sec in cat.sections() {
                assert_eq!(sec.category(), cat);
                assert!(!sec.label().is_empty());
                assert!(!sec.description().is_empty());
                let _ = section_icon(sec);
                flattened.push(sec);
            }
        }
        assert_eq!(flattened.as_slice(), SettingsSection::ALL);
    }

    #[test]
    fn nav_highlight_offsets_increase_monotonically_with_group_spacers() {
        let offsets: Vec<f32> = SettingsSection::ALL
            .iter()
            .copied()
            .map(nav_item_offset_y)
            .collect();
        assert_eq!(offsets[0], NAV_GROUP_HEADER_HEIGHT);
        for pair in offsets.windows(2) {
            assert!(
                pair[1] > pair[0] + NAV_ROW_HEIGHT,
                "expected {} > {} + {}",
                pair[1],
                pair[0],
                NAV_ROW_HEIGHT
            );
        }
        // Workspace is the second item in the first group.
        assert_eq!(
            nav_item_offset_y(SettingsSection::Workspace),
            NAV_GROUP_HEADER_HEIGHT + NAV_ROW_HEIGHT + NAV_ROW_GAP
        );
        // Editor starts the second group after the inter-group divider + header.
        assert_eq!(
            nav_item_offset_y(SettingsSection::Editor),
            NAV_GROUP_HEADER_HEIGHT
                + 2.0 * NAV_ROW_HEIGHT
                + NAV_ROW_GAP
                + NAV_GROUP_TOP_GAP
                + NAV_GROUP_HEADER_HEIGHT
        );
    }

    #[test]
    fn shortcut_groups_are_non_empty_and_cover_all_bindings() {
        let total: usize = SHORTCUT_GROUPS.iter().map(|g| g.items.len()).sum();
        assert_eq!(SHORTCUT_GROUPS.len(), 4);
        assert_eq!(total, 18);
        for group in SHORTCUT_GROUPS {
            assert!(!group.title.is_empty());
            assert!(!group.subtitle.is_empty());
            assert!(!group.items.is_empty());
        }
    }
}
