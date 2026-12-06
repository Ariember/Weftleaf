//! Reusable horizontal-scrolling container for wide Markdown blocks
//! (display math equations, Mermaid diagrams, wide tables, and code blocks).
//!
//! Design goals:
//! - Content narrower than the container renders naturally (centered when `center_when_fits` is
//!   enabled, full-width otherwise) with **no** scrollbar chrome.
//! - Content wider than the container stays intact on one horizontal track (never wrapped or
//!   split vertically and never left-clipped by `justify_center()`), starting cleanly at the left
//!   edge so 100% of the content is reachable via horizontal scrolling.
//! - Provides a sleek pill-shaped bottom [`Scrollbar`] whenever content overflows horizontally,
//!   along with trackpad/horizontal-wheel scrolling ([`ScrollableMask`]) and `Shift + Wheel`
//!   support for standard Windows mice.
//! - Leaves plain vertical mouse-wheel scrolling untouched so scrolling down a long Markdown note
//!   is never trapped when the cursor passes over a wide block.

use gpui_kit::component::scroll::{ScrollableMask, Scrollbar, ScrollbarMode};
use gpui_kit::{
    AnyElement, App, Axis, Bounds, ContentMask, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, Hsla, InspectorElementId, InteractiveElement as _, IntoElement, IsZero as _,
    LayoutId, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Position, RenderOnce,
    ScrollEvent, ScrollHandle, StatefulInteractiveElement as _, Style, Styled as _, ViewElement,
    Window, div, px, relative, transparent_black,
};

/// Callback invoked on left mouse-down inside the scrollable content area (not on the scrollbar).
pub type HScrollMouseDownCallback =
    std::rc::Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App) + 'static>;

/// Callback invoked on left click inside the scrollable content area (not on the scrollbar).
pub type HScrollClickCallback = std::rc::Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// Visual theme tokens for [`HorizontalScrollBox`]'s bottom pill scrollbar.
#[derive(Debug, Clone, Copy)]
pub struct HScrollBarColors {
    pub thumb: Hsla,
    pub thumb_hover: Hsla,
    pub thumb_active: Hsla,
    pub track_hover: Hsla,
}

impl HScrollBarColors {
    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self {
                thumb: gpui_kit::rgba(0x94A3B858).into(),
                thumb_hover: gpui_kit::rgba(0x94A3B890).into(),
                thumb_active: gpui_kit::rgba(0xCBD5E1B8).into(),
                track_hover: gpui_kit::rgba(0xFFFFFF0D).into(),
            }
        } else {
            Self {
                thumb: gpui_kit::rgba(0x64748B44).into(),
                thumb_hover: gpui_kit::rgba(0x64748B78).into(),
                thumb_active: gpui_kit::rgba(0x475569A8).into(),
                track_hover: gpui_kit::rgba(0x0F172A0A).into(),
            }
        }
    }
}

/// Reusable horizontal-scrolling block container with an automatic bottom pill scrollbar.
pub struct HorizontalScrollBox {
    id: ElementId,
    child: AnyElement,
    center_when_fits: bool,
    pad_x: Pixels,
    pad_top: Pixels,
    pad_bottom: Pixels,
    margin_y: Pixels,
    radius: Pixels,
    bg: Option<Hsla>,
    hover_bg: Option<Hsla>,
    border_color: Option<Hsla>,
    cursor_text: bool,
    cursor_pointer: bool,
    scrollbar_colors: HScrollBarColors,
    on_mouse_down: Option<HScrollMouseDownCallback>,
    on_click: Option<HScrollClickCallback>,
}

impl HorizontalScrollBox {
    pub fn new(id: impl Into<ElementId>, child: impl IntoElement, is_dark: bool) -> Self {
        Self {
            id: id.into(),
            child: child.into_any_element(),
            center_when_fits: false,
            pad_x: px(0.0),
            pad_top: px(0.0),
            pad_bottom: px(0.0),
            margin_y: px(0.0),
            radius: px(0.0),
            bg: None,
            hover_bg: None,
            border_color: None,
            cursor_text: false,
            cursor_pointer: false,
            scrollbar_colors: HScrollBarColors::for_dark(is_dark),
            on_mouse_down: None,
            on_click: None,
        }
    }

    /// Centers the child horizontally when it fits within the viewport, and pins it to the left
    /// edge (zero left-clipping) when it overflows and becomes horizontally scrollable.
    pub fn center_when_fits(mut self, center: bool) -> Self {
        self.center_when_fits = center;
        self
    }

    pub fn pad_x(mut self, pad: Pixels) -> Self {
        self.pad_x = pad;
        self
    }

    pub fn pad_top(mut self, pad: Pixels) -> Self {
        self.pad_top = pad;
        self
    }

    pub fn pad_bottom(mut self, pad: Pixels) -> Self {
        self.pad_bottom = pad;
        self
    }

    pub fn my(mut self, margin: Pixels) -> Self {
        self.margin_y = margin;
        self
    }

    pub fn rounded(mut self, radius: Pixels) -> Self {
        self.radius = radius;
        self
    }

    pub fn bg(mut self, color: Hsla) -> Self {
        self.bg = Some(color);
        self
    }

    pub fn hover_bg(mut self, color: Hsla) -> Self {
        self.hover_bg = Some(color);
        self
    }

    pub fn border_color(mut self, color: Hsla) -> Self {
        self.border_color = Some(color);
        self
    }

    pub fn cursor_text(mut self) -> Self {
        self.cursor_text = true;
        self
    }

    pub fn cursor_pointer(mut self) -> Self {
        self.cursor_pointer = true;
        self
    }

    pub fn on_mouse_down(mut self, cb: HScrollMouseDownCallback) -> Self {
        self.on_mouse_down = Some(cb);
        self
    }

    pub fn on_click(mut self, cb: HScrollClickCallback) -> Self {
        self.on_click = Some(cb);
        self
    }
}

impl RenderOnce for HorizontalScrollBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state_id: ElementId = (self.id.clone(), "hscroll-handle").into();
        let scroll_handle = window
            .use_keyed_state(state_id, cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();

        let inner = if self.center_when_fits {
            // Safe horizontal centering:
            // - When child + horizontal padding fits inside the viewport, `min_w_full()` expands
            //   the row to viewport width and the two equal `flex_1` spacers center the child.
            // - When child overflows, `flex_none()` lets the row grow to the full natural width of
            //   the child while both spacers collapse to 0px, keeping x = 0 cleanly at the left
            //   edge with zero negative-x clipping.
            div()
                .flex()
                .flex_row()
                .flex_none()
                .min_w_full()
                .items_center()
                .px(self.pad_x)
                .pt(self.pad_top)
                .pb(self.pad_bottom)
                .child(div().flex_1().min_w_0())
                .child(div().flex_shrink_0().child(self.child))
                .child(div().flex_1().min_w_0())
        } else {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .min_w_full()
                .px(self.pad_x)
                .pt(self.pad_top)
                .pb(self.pad_bottom)
                .child(self.child)
        };

        let viewport_id: ElementId = (self.id.clone(), "hscroll-viewport").into();
        let viewport = div()
            .id(viewport_id)
            .w_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .track_scroll(&scroll_handle)
            .child(inner);

        let bar_colors = self.scrollbar_colors;
        let scrollbar_id: ElementId = (self.id.clone(), "hscroll-bar").into();
        let scrollbar = Scrollbar::horizontal(&scroll_handle)
            .id(scrollbar_id)
            .mode(ScrollbarMode::Always)
            .viewport_from_layout()
            .styles(move |styles| {
                styles
                    .track(|s| s.bg(transparent_black()).width(px(12.0)))
                    .track_hover(|s| s.bg(bar_colors.track_hover).width(px(12.0)))
                    .track_active(|s| s.bg(bar_colors.track_hover).width(px(12.0)))
                    .thumb(|s| {
                        s.bg(bar_colors.thumb)
                            .width(px(5.0))
                            .inset(px(3.0))
                            .radius(px(999.0))
                            .min_length(px(36.0))
                    })
                    .thumb_hover(|s| {
                        s.bg(bar_colors.thumb_hover)
                            .width(px(6.5))
                            .inset(px(2.5))
                            .radius(px(999.0))
                            .min_length(px(36.0))
                    })
                    .thumb_active(|s| {
                        s.bg(bar_colors.thumb_active)
                            .width(px(7.0))
                            .inset(px(2.5))
                            .radius(px(999.0))
                            .min_length(px(36.0))
                    })
            });

        let mask_id: ElementId = (self.id.clone(), "hscroll-mask").into();
        let shift_mask_id: ElementId = (self.id.clone(), "hscroll-shift-wheel").into();

        let mut outer = div()
            .id(self.id)
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden();

        if self.margin_y > px(0.0) {
            outer = outer.my(self.margin_y);
        }
        if self.radius > px(0.0) {
            outer = outer.rounded(self.radius);
        }
        if let Some(bg) = self.bg {
            outer = outer.bg(bg);
        }
        if let Some(border) = self.border_color {
            outer = outer.border_1().border_color(border);
        }
        if let Some(hover_bg) = self.hover_bg {
            outer = outer.hover(move |s| s.bg(hover_bg));
        }
        if self.cursor_text {
            outer = outer.cursor_text();
        } else if self.cursor_pointer {
            outer = outer.cursor_pointer();
        }

        if let Some(cb) = self.on_mouse_down {
            outer = outer.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    cb(event.position, window, cx);
                },
            );
        } else if let Some(click_cb) = self.on_click {
            outer = outer
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    click_cb(window, cx);
                });
        }

        outer
            .child(viewport)
            .child(ScrollableMask::new(Axis::Horizontal, &scroll_handle).id(mask_id))
            .child(ShiftWheelHorizontalMask {
                id: shift_mask_id,
                scroll_handle: scroll_handle.clone(),
            })
            .child(div().absolute().inset_0().child(scrollbar))
    }
}

impl IntoElement for HorizontalScrollBox {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

/// Captures `Shift + Mouse Wheel` over a horizontally-overflowing scroll region so standard
/// Windows mice (without a horizontal tilt-wheel) can scroll wide blocks sideways while leaving
/// normal vertical mouse-wheel scrolling completely free for the parent document.
struct ShiftWheelHorizontalMask {
    id: ElementId,
    scroll_handle: ScrollHandle,
}

impl Element for ShiftWheelHorizontalMask {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style {
            position: Position::Absolute,
            ..Default::default()
        };
        style.inset.top = px(0.0).into();
        style.inset.left = px(0.0).into();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let bounds = hitbox.bounds;
        let hitbox_id = hitbox.id;
        let scroll_handle = self.scroll_handle.clone();
        let line_height = window.line_height();
        let view_id = window.current_view();

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if !(phase.capture()
                    && event.modifiers.shift
                    && hitbox_id.should_handle_scroll(window))
                {
                    return;
                }

                let delta = event.delta.pixel_delta(line_height);
                if !delta.x.is_zero() || delta.y.is_zero() {
                    return;
                }

                let max_x = scroll_handle.max_offset().x;
                if max_x <= px(0.5) {
                    return;
                }

                let mut offset = scroll_handle.offset();
                let current = offset.x.clamp(-max_x, px(0.0));
                let next = (current + delta.y).clamp(-max_x, px(0.0));
                if next != current {
                    offset.x = next;
                    scroll_handle.set_offset(offset);
                    cx.notify(view_id);
                }
                // Consume Shift+Wheel even at the horizontal edge so holding Shift while
                // scrolling sideways doesn't unexpectedly jump the vertical page.
                cx.stop_propagation();
            });
        });
    }
}
