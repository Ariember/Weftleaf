//! Standalone syntax-highlighted [`CodeBlockView`] GPUI component.
//!
//! Can be embedded independently inside any GPUI application without pulling in the full
//! Markdown parser or Weftleaf workspace.

use std::rc::Rc;

use gpui_kit::{
    App, ClipboardItem, ElementId, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    Window, div, px, relative,
};

use crate::icons::MdIcon;
use crate::syntax::{Language, highlight_code};
use crate::theme::{MarkdownTheme, radius};

pub type CodeCopyCallback = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
pub type CodeClickCallback = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// Standalone syntax-highlighted code block card with language badge, optional line numbers,
/// horizontal overflow scrolling, and one-click copy button.
pub struct CodeBlockView {
    id: ElementId,
    language: Option<String>,
    code: String,
    notice: Option<String>,
    theme: MarkdownTheme,
    show_line_numbers: bool,
    on_copy: Option<CodeCopyCallback>,
    on_click: Option<CodeClickCallback>,
}

impl CodeBlockView {
    pub fn new(
        id: impl Into<ElementId>,
        language: Option<String>,
        code: impl Into<String>,
        theme: &MarkdownTheme,
    ) -> Self {
        Self {
            id: id.into(),
            language,
            code: code.into(),
            notice: None,
            theme: theme.clone(),
            show_line_numbers: theme.show_code_line_numbers,
            on_copy: None,
            on_click: None,
        }
    }

    pub fn notice(mut self, notice: Option<String>) -> Self {
        self.notice = notice;
        self
    }

    pub fn show_line_numbers(mut self, show: bool) -> Self {
        self.show_line_numbers = show;
        self
    }

    pub fn on_copy(mut self, f: CodeCopyCallback) -> Self {
        self.on_copy = Some(f);
        self
    }

    pub fn on_click(mut self, f: CodeClickCallback) -> Self {
        self.on_click = Some(f);
        self
    }
}

impl IntoElement for CodeBlockView {
    type Element = gpui_kit::AnyElement;

    fn into_element(self) -> Self::Element {
        let t = &self.theme;
        let lines = highlight_code(self.language.as_deref(), &self.code);
        let line_count = lines.len();
        let lang_label = Language::display_label(self.language.as_deref());
        let show_gutter = self.show_line_numbers && line_count > 1;
        let gutter_digits = line_count.to_string().len().max(2);
        let gutter_width = (gutter_digits as f32 * 8.2) + 14.0;

        let copy_payload = self.code.trim_end_matches(['\r', '\n']).to_string();
        let copy_cb = self.on_copy.clone();
        let copy_btn_id = ElementId::Name(SharedString::from(format!("{}-copy", self.id)));
        let scroll_id = ElementId::Name(SharedString::from(format!("{}-scroll", self.id)));
        let hover_bg = t.code_copy_hover_bg;

        let copy_button = div()
            .id(copy_btn_id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(radius::SM)
            .cursor_pointer()
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text_secondary)
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copy_payload.clone()));
                if let Some(cb) = &copy_cb {
                    cb(copy_payload.clone(), window, cx);
                }
            })
            .child(MdIcon::Copy.render(16.0, t.text_secondary))
            .child("复制");

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(12.0))
            .py(px(7.0))
            .bg(t.code_header_bg)
            .border_b_1()
            .border_color(t.code_border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(MdIcon::Code.render(16.5, t.code_lang_badge_text))
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(1.5))
                            .rounded(radius::XS)
                            .bg(t.code_lang_badge_bg)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.code_lang_badge_text)
                            .child(lang_label),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(format!("{line_count} 行")),
                    ),
            )
            .child(copy_button);

        let mut code_rows = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_full()
            .py(px(10.0))
            .px(px(12.0))
            .gap(px(1.0))
            .font_family(t.mono_font_family.clone())
            .text_size(px((t.base_font_size - 2.0).max(12.5)))
            .line_height(relative(1.58))
            .text_color(t.syntax.plain);

        for (idx, hl_line) in lines.iter().enumerate() {
            let line_text = if hl_line.text.is_empty() {
                SharedString::from(" ")
            } else {
                SharedString::from(hl_line.text.clone())
            };
            let gpui_hl = hl_line.to_gpui_highlights(&t.syntax);
            let styled = if gpui_hl.is_empty() {
                StyledText::new(line_text)
            } else {
                StyledText::new(line_text).with_highlights(gpui_hl)
            };

            let mut row = div().flex().flex_row().items_start().whitespace_nowrap();
            if show_gutter {
                row = row.child(
                    div()
                        .w(px(gutter_width))
                        .flex_shrink_0()
                        .pr(px(12.0))
                        .text_right()
                        .text_size(px((t.base_font_size - 3.0).max(11.5)))
                        .text_color(t.code_gutter)
                        .child(format!("{}", idx + 1)),
                );
            }
            row = row.child(div().flex_shrink_0().child(styled));
            code_rows = code_rows.child(row);
        }

        let mut card = div()
            .id(self.id)
            .flex()
            .flex_col()
            .w_full()
            .my(px(8.0))
            .rounded(radius::LG)
            .bg(t.code_bg)
            .border_1()
            .border_color(t.code_border)
            .overflow_hidden()
            .child(header);

        if let Some(notice) = self.notice {
            card = card.child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(t.warn_bg)
                    .border_b_1()
                    .border_color(t.warn_border)
                    .text_size(px(12.0))
                    .text_color(t.warn_text)
                    .child(notice),
            );
        }

        card = card.child(
            div()
                .id(scroll_id)
                .w_full()
                .overflow_x_scroll()
                .child(code_rows),
        );

        if let Some(click_cb) = self.on_click {
            card = card
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    click_cb(window, cx);
                });
        }

        card.into_any_element()
    }
}
