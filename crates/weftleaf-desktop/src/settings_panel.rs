//! Modal Management & Settings Panel (`管理面板`), opened from the bottom of the
//! left sidebar rail, `Ctrl+,`, or the Command Palette.
//!
//! Every control maps directly to real persisted `UserConfig` fields or live
//! `weftleafd` IPC actions — no placeholder toggles or mocked metrics.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use weftleaf_core::{
    EDITOR_FONT_SIZE_MAX, EDITOR_FONT_SIZE_MIN, IndexState, PREVIEW_FONT_SIZE_MAX,
    PREVIEW_FONT_SIZE_MIN, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN,
};

use crate::icons::{
    WeftleafIcon, compact_icon_button, icon_size, labeled_icon_button, sized_icon,
    status_bar_icon_button,
};
use crate::theme::{ThemePreference, WeftleafPalette};
use crate::view_models::{SettingsSection, ViewMode};
use crate::views::{WeftleafApp, app_logo, kbd_hint};

const SHORTCUT_REFERENCE: &[(&str, &str)] = &[
    ("Ctrl + ,", "打开 / 关闭管理面板"),
    ("Ctrl + P", "快速打开笔记或标题"),
    ("Ctrl + Shift + F", "全库全文搜索"),
    ("Ctrl + Shift + P", "命令面板"),
    ("Ctrl + N", "新建 Markdown 笔记"),
    ("Ctrl + S", "保存当前笔记"),
    ("Ctrl + O", "打开 / 切换笔记目录"),
    ("Ctrl + B", "折叠 / 展开左侧栏"),
    ("Ctrl + Shift + V", "切换 源码 / 分栏 / 预览 视图"),
    ("Ctrl + Shift + O", "切换右侧大纲与反链栏"),
    ("Ctrl + G", "打开 / 切换关系图谱"),
    ("Alt + ← / →", "导航历史后退 / 前进"),
    ("Ctrl + F", "当前文档内查找（编辑器原生）"),
    ("Ctrl + Z / Y", "撤销 / 重做（编辑器原生）"),
    ("Esc", "关闭当前浮层或面板"),
];

impl WeftleafApp {
    pub(crate) fn render_settings_modal_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let section = self.settings_section;

        let nav_column = self.render_settings_nav(section, p, cx);
        let content_body = match section {
            SettingsSection::Appearance => self.render_settings_appearance(p, cx),
            SettingsSection::Editor => self.render_settings_editor(p, cx),
            SettingsSection::Preview => self.render_settings_preview(p, cx),
            SettingsSection::Files => self.render_settings_files(p, cx),
            SettingsSection::Service => self.render_settings_service(p, cx),
            SettingsSection::About => self.render_settings_about(p, cx),
        };

        let content_header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(22.0))
            .py(px(14.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(15.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(section.label()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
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
            .bg(p.panel_bg)
            .child(content_header)
            .child(
                div()
                    .id("settings-content-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(22.0))
                    .py(px(16.0))
                    .gap(px(16.0))
                    .child(content_body),
            );

        div()
            .id("settings-modal-card")
            .w(px(820.0))
            .max_w_full()
            .h(px(580.0))
            .max_h_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .rounded(px(10.0))
            .bg(p.panel_bg)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(nav_column)
            .child(content_column)
            .into_any_element()
    }

    fn render_settings_nav(
        &self,
        active: SettingsSection,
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

        let nav_items = SettingsSection::ALL.iter().copied().map(|sec| {
            let selected = sec == active;
            let icon = section_icon(sec);
            let icon_color = if selected { p.accent } else { p.text_secondary };
            let text_color = if selected {
                p.text_primary
            } else {
                p.text_secondary
            };

            div()
                .id(("settings-nav", sec as usize))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .h(px(34.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .when(selected, |el| {
                    el.bg(p.selected_bg).font_weight(FontWeight::MEDIUM)
                })
                .hover(move |s| s.bg(if selected { p.selected_bg } else { p.hover_bg }))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.settings_section = sec;
                    view.settings_reset_confirm = false;
                    if sec == SettingsSection::Service {
                        if view.diagnostics_report.is_none() && !view.diagnostics_loading {
                            view.refresh_diagnostics(cx);
                        }
                        if view.vault.is_some() {
                            view.refresh_daemon_status(cx);
                        }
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
                )
        });

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(196.0))
            .h_full()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .px(px(16.0))
                    .pt(px(16.0))
                    .pb(px(12.0))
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
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px(px(10.0))
                    .gap(px(3.0))
                    .children(nav_items),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(14.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border)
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
        let default_mode = ViewMode::from_config_str(&cfg.default_view_mode);
        let ui_font = cfg.ui_font_size;

        let theme_control = segmented_shell(
            p,
            ThemePreference::ALL.iter().copied().map(|pref| {
                let selected = pref == current_theme;
                segmented_option(
                    ("set-theme", pref as usize),
                    pref.label(),
                    selected,
                    false,
                    p,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.set_theme_preference(pref, window, cx);
                }))
            }),
        );

        let ui_font_control = stepper_control(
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
        );

        let view_mode_control = segmented_shell(
            p,
            ViewMode::ALL.iter().copied().map(|mode| {
                let selected = mode == default_mode;
                segmented_option(
                    ("set-default-vm", mode as usize),
                    mode.label(),
                    selected,
                    false,
                    p,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.user_config.default_view_mode = mode.as_config_str().to_string();
                    if !view.graph_open {
                        view.view_mode = mode;
                    }
                    view.apply_runtime_preferences(window, cx);
                }))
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
            .accessibility_label("显示右侧大纲与反链栏")
            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                if view.inspector_open != *checked {
                    view.toggle_inspector(cx);
                }
            }));

        let theme_desc = if self.theme_override.is_some() {
            "当前窗口通过启动参数临时覆盖了主题；点击选项将立即切换并保存至 config.toml"
        } else {
            "控制整体浅色、深色或跟随 Windows 系统外观"
        };

        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(settings_group(
                "主题与视觉",
                p,
                vec![
                    setting_row("主题模式", theme_desc, theme_control, p, false),
                    setting_row(
                        "界面字号",
                        "控制控件与侧栏基础字号（12–16 px，默认 14 px）",
                        ui_font_control,
                        p,
                        true,
                    ),
                    setting_row(
                        "界面语言",
                        "当前内置简体中文，配置架构已预留多语言扩展",
                        pill_badge("简体中文 (zh-CN)", p.accent_soft, p.accent),
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "工作区布局",
                p,
                vec![
                    setting_row(
                        "默认工作区视图",
                        "选择打开笔记时的默认视图模式并同步切换当前视图",
                        view_mode_control,
                        p,
                        false,
                    ),
                    setting_row(
                        "显示左侧文件栏",
                        "展开或折叠文件树与标签导航面板（快捷键 Ctrl+B）",
                        sidebar_switch,
                        p,
                        true,
                    ),
                    setting_row(
                        "显示右侧大纲 / 反链栏",
                        "在打开笔记时显示文档大纲、反向链接与出链上下文（Ctrl+Shift+O）",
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
        let lh_control = segmented_shell(
            p,
            line_heights.iter().enumerate().map(|(idx, (label, val))| {
                let selected = (line_height - *val).abs() < 0.05;
                let target = *val;
                segmented_option(("set-ed-lh", idx), label, selected, false, p).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.user_config.editor_line_height = target;
                        view.apply_runtime_preferences(window, cx);
                    }),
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

        let tab_control = segmented_shell(
            p,
            [("2 空格", 2u8), ("4 空格", 4u8)]
                .into_iter()
                .enumerate()
                .map(|(idx, (label, spaces))| {
                    let selected = tab_size == spaces;
                    segmented_option(("set-ed-tab", idx), label, selected, false, p).on_click(
                        cx.listener(move |view, _, window, cx| {
                            view.user_config.editor_tab_size = spaces;
                            view.apply_runtime_preferences(window, cx);
                        }),
                    )
                }),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(settings_group(
                "源码排版",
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
                "编辑行为",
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
                    setting_row(
                        "Tab 缩进宽度",
                        "按 Tab 键插入的空格数量，适用于列表与代码块缩进",
                        tab_control,
                        p,
                        true,
                    ),
                ],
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
        let lh_control = segmented_shell(
            p,
            preview_lhs.iter().enumerate().map(|(idx, (label, val))| {
                let selected = (line_height - *val).abs() < 0.05;
                let target = *val;
                segmented_option(("set-pv-lh", idx), label, selected, false, p).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.user_config.preview_line_height = target;
                        view.apply_runtime_preferences(window, cx);
                    }),
                )
            }),
        );

        let widths: &[(&str, f32)] = &[
            ("680px", 680.0),
            ("780px", 780.0),
            ("920px", 920.0),
            ("1200px", 1200.0),
        ];
        let width_control = segmented_shell(
            p,
            widths.iter().enumerate().map(|(idx, (label, val))| {
                let selected = (max_width - *val).abs() < 10.0;
                let target = *val;
                segmented_option(("set-pv-width", idx), label, selected, false, p).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.user_config.preview_max_width = target;
                        view.apply_runtime_preferences(window, cx);
                    }),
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

        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(settings_group(
                "Markdown 原生预览排版",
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
                    setting_row(
                        "最大阅读宽度",
                        "单栏预览模式下正文内容的最大排布宽度（默认 780px）",
                        width_control,
                        p,
                        true,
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
            .into_any_element()
    }

    fn render_settings_files(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let auto_save = cfg.auto_save_file;
        let auto_save_delay = cfg.auto_save_delay_ms;
        let recovery_enabled = cfg.recovery_drafts_enabled;

        let auto_save_switch = Switch::new("set-auto-save")
            .small()
            .checked(auto_save)
            .color(p.accent)
            .accessibility_label("开启自动保存文件")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.auto_save_file = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let delays: &[(&str, u64)] = &[
            ("1 秒", 1000),
            ("1.5 秒", 1500),
            ("3 秒", 3000),
            ("5 秒", 5000),
        ];
        let delay_control = segmented_shell(
            p,
            delays.iter().enumerate().map(|(idx, (label, ms))| {
                let selected = auto_save_delay == *ms;
                let target = *ms;
                let mut opt =
                    segmented_option(("set-auto-save-delay", idx), label, selected, !auto_save, p);
                if auto_save {
                    opt = opt.on_click(cx.listener(move |view, _, window, cx| {
                        view.user_config.auto_save_delay_ms = target;
                        view.apply_runtime_preferences(window, cx);
                    }));
                }
                opt
            }),
        );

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
            pill_badge(
                format!("{} 个待处理草稿", self.unresolved_recoveries),
                p.status_warn_bg,
                p.status_warn,
            )
        } else {
            pill_badge("无未处理草稿", p.hover_bg, p.text_secondary)
        };

        let mut stack = div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(settings_group(
                "保存与恢复保护",
                p,
                vec![
                    setting_row(
                        "自动保存文件",
                        "编辑停顿后经安全写入路径自动落盘；输入法组合中、只读模式或存在外部冲突时绝不自动覆盖",
                        auto_save_switch,
                        p,
                        false,
                    ),
                    setting_row(
                        "自动保存防抖延迟",
                        "停止输入后等待指定时长再执行自动保存（需先开启自动保存）",
                        delay_control,
                        p,
                        true,
                    ),
                    setting_row(
                        "崩溃恢复草稿",
                        "未保存修改在 1.5 秒防抖后写入独立恢复区（输入法组合态绝不触发）",
                        recovery_switch,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group(
                "笔记库工作区",
                p,
                vec![
                    setting_row("当前笔记目录", vault_desc, vault_actions, p, false),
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
                        .px(px(14.0))
                        .py(px(10.0))
                        .when(idx > 0, |el| el.border_t_1().border_color(p.border))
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
            stack = stack.child(settings_group("配置文件提示", p, warn_items));
        }

        stack.into_any_element()
    }

    fn render_settings_service(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let idle_secs = self.user_config.idle_shutdown_secs;
        let idle_options: &[(&str, u64)] = &[
            ("30 秒", 30),
            ("60 秒", 60),
            ("5 分钟", 300),
            ("不自动退出", 0),
        ];
        let idle_control = segmented_shell(
            p,
            idle_options.iter().enumerate().map(|(idx, (label, secs))| {
                let selected = idle_secs == *secs;
                let target = *secs;
                segmented_option(("set-idle-timeout", idx), label, selected, false, p).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.user_config.idle_shutdown_secs = target;
                        view.apply_runtime_preferences(window, cx);
                        view.refresh_daemon_status(cx);
                    }),
                )
            }),
        );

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

        // Diagnostics card contents (fetched live via daemon IPC)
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

        let mut diag_rows: Vec<AnyElement> = Vec::new();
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
        diag_rows.push(setting_row(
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
        ));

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

            diag_rows.push(kv_row("进程与会话", proc_summary, None, p, cx));
            diag_rows.push(kv_row("版本与协议", version_summary, None, p, cx));
            diag_rows.push(kv_row("数据库 Schema", schema_summary, None, p, cx));
            diag_rows.push(kv_row(
                "Profile 目录",
                diag.profile_dir.clone(),
                Some(("copy-profile-dir", diag.profile_dir.clone(), "Profile 目录")),
                p,
                cx,
            ));
            diag_rows.push(kv_row(
                "IPC Named Pipe",
                diag.pipe_name.clone(),
                Some(("copy-pipe-name", diag.pipe_name.clone(), "Named Pipe 路径")),
                p,
                cx,
            ));

            let warnings_text = if diag.recoverable_warnings.is_empty() {
                "无告警".to_string()
            } else {
                diag.recoverable_warnings.join("；")
            };
            diag_rows.push(kv_row("可恢复告警", warnings_text, None, p, cx));
        } else if let Some(err) = &self.diagnostics_error {
            diag_rows.push(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(p.border)
                    .text_size(px(12.0))
                    .text_color(p.status_err)
                    .child(format!("获取诊断信息失败：{} ({})", err.message, err.code))
                    .into_any_element(),
            );
        } else {
            let profile_display = self.service_client.profile_display().to_string();
            let pipe_name = self.service_client.pipe_name().to_string();
            diag_rows.push(kv_row(
                "Profile 目录",
                profile_display.clone(),
                Some(("copy-profile-dir", profile_display, "Profile 目录")),
                p,
                cx,
            ));
            diag_rows.push(kv_row(
                "IPC Named Pipe",
                pipe_name.clone(),
                Some(("copy-pipe-name", pipe_name, "Named Pipe 路径")),
                p,
                cx,
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(settings_group(
                "后台进程策略",
                p,
                vec![setting_row(
                    "无客户端空闲自动退出",
                    "所有窗口与命令行断开后等待该时长自动退出 weftleafd（默认 60 秒）",
                    idle_control,
                    p,
                    false,
                )],
            ))
            .child(settings_group(
                "派生索引维护",
                p,
                vec![
                    setting_row(
                        "当前索引状态",
                        idx_detail,
                        pill_badge(idx_label, idx_bg, idx_fg),
                        p,
                        false,
                    ),
                    setting_row(
                        "扫描与重建操作",
                        "重建派生索引（index.sqlite）不会删除或修改任何笔记原文与恢复草稿",
                        index_actions,
                        p,
                        true,
                    ),
                ],
            ))
            .child(settings_group("运行诊断（实时 IPC）", p, diag_rows))
            .into_any_element()
    }

    fn render_settings_about(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let shortcut_rows: Vec<AnyElement> = SHORTCUT_REFERENCE
            .iter()
            .enumerate()
            .map(|(idx, (keys, label))| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .when(idx > 0, |el| el.border_t_1().border_color(p.border))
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

        let about_card = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .px(px(14.0))
            .py(px(14.0))
            .child(app_logo(44.0))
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
            .gap(px(16.0))
            .child(settings_group("关于笺织", p, vec![about_card]))
            .child(settings_group(
                "重置配置",
                p,
                vec![setting_row(
                    "恢复默认软件设置",
                    "将主题、字号、编辑器、预览与自动保存等偏好恢复为默认值，保留当前笔记目录与窗口尺寸",
                    reset_control,
                    p,
                    false,
                )],
            ))
            .child(settings_group("全局快捷键速览", p, shortcut_rows))
            .into_any_element()
    }
}

fn section_icon(sec: SettingsSection) -> WeftleafIcon {
    match sec {
        SettingsSection::Appearance => WeftleafIcon::Palette,
        SettingsSection::Editor => WeftleafIcon::SquarePen,
        SettingsSection::Preview => WeftleafIcon::BookOpen,
        SettingsSection::Files => WeftleafIcon::Folders,
        SettingsSection::Service => WeftleafIcon::Database,
        SettingsSection::About => WeftleafIcon::Keyboard,
    }
}

fn settings_group(title: &'static str, p: WeftleafPalette, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .px(px(2.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_secondary)
                .child(title),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(8.0))
                .bg(p.window_bg)
                .border_1()
                .border_color(p.border)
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
        .gap(px(16.0))
        .px(px(14.0))
        .py(px(11.0))
        .when(top_border, |el| el.border_t_1().border_color(p.border))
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
    cx: &Context<WeftleafApp>,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(8.5))
        .border_t_1()
        .border_color(p.border)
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

fn segmented_shell(p: WeftleafPalette, items: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(px(7.0))
        .bg(p.hover_bg)
        .children(items)
}

fn segmented_option(
    id: (&'static str, usize),
    label: &'static str,
    selected: bool,
    disabled: bool,
    p: WeftleafPalette,
) -> gpui_kit::Stateful<Div> {
    div()
        .id(id)
        .px(px(9.0))
        .py(px(3.0))
        .rounded(px(5.0))
        .text_size(px(12.0))
        .when(!disabled, |el| el.cursor_pointer())
        .when(disabled, |el| el.opacity(0.45))
        .when(selected, |el| {
            el.bg(p.panel_bg)
                .text_color(p.text_primary)
                .font_weight(FontWeight::MEDIUM)
                .shadow_xs()
        })
        .when(!selected && !disabled, |el| {
            el.text_color(p.text_secondary)
                .hover(move |s| s.text_color(p.text_primary))
        })
        .when(!selected && disabled, |el| el.text_color(p.text_secondary))
        .child(label)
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
        .rounded(px(7.0))
        .bg(p.panel_bg)
        .border_1()
        .border_color(p.border)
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
    fn every_settings_section_has_non_empty_label_and_description() {
        assert_eq!(SettingsSection::ALL.len(), 6);
        for &sec in SettingsSection::ALL {
            assert!(!sec.label().is_empty());
            assert!(!sec.description().is_empty());
            let _ = section_icon(sec);
        }
    }
}
