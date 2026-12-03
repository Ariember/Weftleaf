use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, Window, div, px,
};
use weftleaf_core::{CoreError, DaemonStatus};

use crate::editor_adapter::EditorAdapter;
use crate::service_client::{DaemonSnapshot, ServiceClientHandle};
use crate::theme::{ThemePreference, WeftleafPalette, apply_theme};

const S0_SCRATCHPAD_SEED: &str = "# Weftleaf · 笺织（S0 技术验证工作台）\n\n\
这是 S0 阶段的本地源码编辑验证缓冲区，用于验证以下真实能力：\n\n\
1. GPUI + GPUI Kit 默认后端在 Windows 下的真实窗口绘制与高 DPI 清晰度\n\
2. 中文输入法（IME）拼音组合、选词、退格、取消、回车与候选窗跟随\n\
3. 撤销 / 重做（Ctrl+Z / Ctrl+Y）、选择、复制粘贴、页内查找（Ctrl+F）\n\
4. 独立单实例后台服务（weftleafd）的命名管道 IPC 握手与状态回报\n\n\
> 当前为 S0 内存草稿，不写入磁盘。真实文件打开、编辑、安全保存与冲突处理将在 S1 接入。\n";

pub struct WeftleafApp {
    service_client: ServiceClientHandle,
    theme_pref: ThemePreference,
    palette: WeftleafPalette,
    sidebar_open: bool,
    editor: EditorAdapter,
    daemon_loading: bool,
    daemon_capabilities: Vec<String>,
    daemon_status: Option<DaemonStatus>,
    daemon_error: Option<CoreError>,
    latest_status_seq: u64,
    _status_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WeftleafApp {
    pub fn new(
        service_client: ServiceClientHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme_pref = ThemePreference::System;
        let palette = apply_theme(theme_pref, window.appearance(), cx);

        let editor = EditorAdapter::new(
            S0_SCRATCHPAD_SEED,
            "开始输入 Markdown 或中文文本…",
            window,
            cx,
            |view, _, cx| {
                view.editor.bump_revision();
                cx.notify();
            },
        );

        let appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            view.palette = apply_theme(view.theme_pref, window.appearance(), cx);
            cx.notify();
        });

        let mut app = Self {
            service_client,
            theme_pref,
            palette,
            sidebar_open: true,
            editor,
            daemon_loading: true,
            daemon_capabilities: Vec::new(),
            daemon_status: None,
            daemon_error: None,
            latest_status_seq: 0,
            _status_task: None,
            _subscriptions: vec![appearance_sub],
        };

        app.refresh_daemon_status(cx);
        app
    }

    fn refresh_daemon_status(&mut self, cx: &mut Context<Self>) {
        self.latest_status_seq = self.latest_status_seq.saturating_add(1);
        let seq = self.latest_status_seq;
        self.daemon_loading = true;
        cx.notify();

        let rx = self.service_client.request_status(seq);
        let task = cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_status_seq {
                    // Discard stale async response.
                    return;
                }
                view.daemon_loading = false;
                match result {
                    Ok(DaemonSnapshot {
                        request_seq,
                        handshake,
                        status,
                        error,
                    }) if request_seq == view.latest_status_seq => {
                        view.daemon_capabilities =
                            handshake.map(|h| h.capabilities).unwrap_or_default();
                        view.daemon_status = status;
                        view.daemon_error = error;
                    }
                    Ok(_) => return,
                    Err(_) => {
                        view.daemon_capabilities.clear();
                        view.daemon_status = None;
                        view.daemon_error = Some(CoreError::new(
                            weftleaf_core::ErrorCode::TransportDisconnected,
                            "background IPC channel closed before responding",
                        ));
                    }
                }
                cx.notify();
            });
        });
        self._status_task = Some(task);
    }

    fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_pref = self.theme_pref.cycle();
        self.palette = apply_theme(self.theme_pref, window.appearance(), cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        cx.notify();
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let theme_label = format!("主题: {}", self.theme_pref.label());
        let sidebar_label = if self.sidebar_open {
            "隐藏侧栏"
        } else {
            "显示侧栏"
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(44.0))
            .px(px(14.0))
            .bg(p.window_bg)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        Button::new("toggle-sidebar")
                            .ghost()
                            .compact()
                            .label(sidebar_label)
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_sidebar(cx))),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Weftleaf · 笺织"),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.accent_soft)
                            .text_color(p.accent)
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child("S0 原型"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("refresh-daemon")
                            .outline()
                            .compact()
                            .label(if self.daemon_loading {
                                "连接后台中…"
                            } else {
                                "刷新后台状态"
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_daemon_status(cx);
                            })),
                    )
                    .child(
                        Button::new("cycle-theme")
                            .outline()
                            .compact()
                            .label(theme_label)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.cycle_theme(window, cx);
                            })),
                    ),
            )
    }

    fn render_sidebar(&self) -> impl IntoElement {
        let p = self.palette;

        let daemon_card = if let Some(status) = &self.daemon_status {
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(p.panel_bg)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().size(px(8.0)).rounded_full().bg(p.status_ok))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("weftleafd 已连接"),
                        ),
                )
                .child(self.kv_row("PID", format!("{}", status.pid)))
                .child(self.kv_row(
                    "版本",
                    format!("v{} (proto v{})", status.version, status.protocol_version),
                ))
                .child(self.kv_row("连接数", format!("{}", status.active_clients)))
                .child(self.kv_row("索引状态", status.index_state.to_string()))
                .child(self.kv_row("空闲退出", format!("{}s", status.idle_shutdown_secs)))
                .child(self.kv_row("IPC 能力", self.daemon_capabilities.join(", ")))
        } else if let Some(err) = &self.daemon_error {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(p.status_err_bg)
                .border_1()
                .border_color(p.status_err)
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(p.status_err)
                        .child(format!("后台未连接 ({})", err.code)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_primary)
                        .child(err.message.clone()),
                )
        } else {
            div()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(p.panel_bg)
                .border_1()
                .border_color(p.border)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child("正在握手连接本地后台服务…")
        };

        div()
            .flex()
            .flex_col()
            .w(px(260.0))
            .h_full()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .p(px(12.0))
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child("活动缓冲区"),
                    )
                    .child(
                        div()
                            .id("scratchpad-entry")
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .bg(p.selected_bg)
                            .hover(|style| style.bg(p.hover_bg))
                            .text_size(px(13.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("S0 源码编辑草稿（内存）"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child("本地后台服务 (IPC)"),
                    )
                    .child(daemon_card),
            )
            .child(
                div()
                    .mt_auto()
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "Profile: {}",
                                self.service_client.profile_display()
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!("Pipe: {}", self.service_client.pipe_name())),
                    ),
            )
    }

    fn kv_row(&self, key: &str, value: String) -> impl IntoElement {
        let p = self.palette;
        div()
            .flex()
            .flex_row()
            .justify_between()
            .text_size(px(11.0))
            .child(
                div()
                    .text_color(p.text_secondary)
                    .child(SharedString::from(key.to_string())),
            )
            .child(div().text_color(p.text_primary).child(value))
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let metrics = self.editor.metrics(cx);

        let daemon_summary = if let Some(status) = &self.daemon_status {
            format!(
                "weftleafd PID {} · {} 客户端 · 运行 {}s",
                status.pid, status.active_clients, status.uptime_secs
            )
        } else if let Some(err) = &self.daemon_error {
            format!("后台断开: {}", err.code)
        } else {
            "后台连接中…".to_string()
        };

        let dot_color = if self.daemon_status.is_some() {
            p.status_ok
        } else if self.daemon_error.is_some() {
            p.status_err
        } else {
            p.status_warn
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(28.0))
            .px(px(12.0))
            .bg(p.window_bg)
            .border_t_1()
            .border_color(p.border)
            .text_size(px(12.0))
            .text_color(p.text_secondary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().size(px(7.0)).rounded_full().bg(dot_color))
                    .child(daemon_summary),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.0))
                    .when(metrics.is_composing, |el| {
                        el.child(
                            div()
                                .text_color(p.accent)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child("IME 组合中"),
                        )
                    })
                    .child(format!("Buf rev {}", metrics.buffer_revision))
                    .child(format!("行 {}, 列 {}", metrics.line, metrics.column))
                    .child(format!(
                        "{} 行 · {} 字符",
                        metrics.line_count, metrics.char_count
                    ))
                    .child("UTF-8"),
            )
    }
}

impl Drop for WeftleafApp {
    fn drop(&mut self) {
        self.service_client.shutdown();
    }
}

impl Render for WeftleafApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text_primary)
            .child(self.render_top_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.sidebar_open, |el| el.child(self.render_sidebar()))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(p.panel_bg)
                            .px(px(20.0))
                            .py(px(14.0))
                            .child(self.editor.render_editor(&p)),
                    ),
            )
            .child(self.render_status_bar(cx))
    }
}
