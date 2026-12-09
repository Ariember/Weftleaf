//! Weftleaf UI primitives ("笺织 · Soft Paper"): elevation, motion and the
//! small set of animated controls every surface shares.
//!
//! Geometry comes from [`crate::theme::radius`]; this module adds the parts a
//! static style cannot express:
//!
//! * [`elevation`] — layered, low-contrast shadows so white cards float instead
//!   of sitting behind hard outlines.
//! * [`motion`] — one set of durations, easings and springs.
//! * [`HoverFill`] — row/list hover that fades in and out instead of snapping.
//! * [`Segmented`] — segmented control whose thumb glides between options.
//! * [`SpringHighlight`] — selection indicator that slides along a list.
//!
//! All motion goes through GPUI's transition/spring helpers, which honour the
//! platform reduced-motion preference and stop requesting frames once settled,
//! so an idle window costs nothing extra.

use std::rc::Rc;

use gpui_kit::base::{spring, transition};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    AnyElement, App, BoxShadow, ClickEvent, Div, ElementId, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, RenderOnce, Rgba,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px,
};

use crate::icons::{WeftleafIcon, icon_size, sized_icon};
use crate::theme::{WeftleafPalette, radius};

/// Layered shadow recipes. Each level stacks a tight contact shadow with a wide,
/// faint ambient one, which reads as "lifted paper" rather than a drop shadow.
pub mod elevation {
    use super::*;

    /// Shadow tint: cool ink on light paper, plain black on dark surfaces.
    fn ink(p: &WeftleafPalette, alpha: f32) -> Hsla {
        if p.is_dark {
            hsla(0.0, 0.0, 0.0, (alpha * 3.2).min(0.6))
        } else {
            hsla(222.0 / 360.0, 0.32, 0.20, alpha)
        }
    }

    /// Cards resting on the canvas (settings groups, notice cards).
    pub fn raised(p: &WeftleafPalette) -> Vec<BoxShadow> {
        vec![
            BoxShadow::new(px(0.0), px(1.0), ink(p, 0.04)).blur_radius(px(2.0)),
            BoxShadow::new(px(0.0), px(2.0), ink(p, 0.03)).blur_radius(px(8.0)),
        ]
    }

    /// The selected thumb of a segmented control.
    pub fn thumb(p: &WeftleafPalette) -> Vec<BoxShadow> {
        vec![
            BoxShadow::new(px(0.0), px(1.0), ink(p, 0.10)).blur_radius(px(2.0)),
            BoxShadow::new(px(0.0), px(1.0), ink(p, 0.05))
                .blur_radius(px(4.0))
                .spread_radius(px(0.5)),
        ]
    }

    /// Small floating chips over content (graph legend, hover cards).
    pub fn hovering(p: &WeftleafPalette) -> Vec<BoxShadow> {
        vec![
            BoxShadow::new(px(0.0), px(1.0), ink(p, 0.06)).blur_radius(px(3.0)),
            BoxShadow::new(px(0.0), px(6.0), ink(p, 0.08)).blur_radius(px(16.0)),
        ]
    }

    /// Dialogs and popovers floating above a dimmed backdrop.
    pub fn floating(p: &WeftleafPalette) -> Vec<BoxShadow> {
        vec![
            BoxShadow::new(px(0.0), px(1.0), ink(p, 0.06)).blur_radius(px(3.0)),
            BoxShadow::new(px(0.0), px(12.0), ink(p, 0.10)).blur_radius(px(32.0)),
            BoxShadow::new(px(0.0), px(28.0), ink(p, 0.12))
                .blur_radius(px(64.0))
                .spread_radius(px(-12.0)),
        ]
    }
}

/// Shared motion vocabulary.
pub mod motion {
    use std::time::Duration;

    use gpui_kit::base::{Spring, Transition};
    use gpui_kit::{Animation, ease_out_quint};

    /// Hover fades: quick enough to feel direct, slow enough to read as smooth.
    pub const HOVER: Duration = Duration::from_millis(140);
    /// Popover / dialog entrance.
    pub const ENTER: Duration = Duration::from_millis(220);
    /// Content swaps inside an already-open surface (settings sections).
    pub const SWAP: Duration = Duration::from_millis(180);
    /// Collapsible side panels (left file sidebar and right inspector).
    pub const PANEL: Duration = Duration::from_millis(220);

    /// Lightly damped spring for sliding thumbs and selection indicators.
    pub const SLIDE: Spring = Spring::new(Duration::from_millis(300))
        .with_damping(0.86)
        .with_epsilon(0.1);

    /// Value transition used for hover fills (GPUI's default ease-out curve).
    pub fn hover() -> Transition {
        Transition::new(HOVER)
    }

    /// Value transition used for collapsible side panels (width slide + reveal).
    pub fn panel() -> Transition {
        Transition::new(PANEL).ease(ease_out_quint())
    }

    /// Oneshot entrance animation for floating surfaces.
    pub fn enter() -> Animation {
        Animation::new(ENTER).with_easing(ease_out_quint())
    }

    /// Oneshot animation for content replaced inside an open surface.
    pub fn swap() -> Animation {
        Animation::new(SWAP).with_easing(ease_out_quint())
    }
}

/// Mixes two colours in premultiplied RGB, so fading from a transparent
/// colour never passes through a dark fringe.
pub fn mix(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let a: Rgba = from.to_rgb();
    let b: Rgba = to.to_rgb();
    let alpha = a.a + (b.a - a.a) * t;
    if alpha <= f32::EPSILON {
        return hsla(0.0, 0.0, 0.0, 0.0);
    }
    let channel = |ca: f32, cb: f32| ((ca * a.a) + ((cb * b.a) - (ca * a.a)) * t) / alpha;
    Rgba {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: alpha,
    }
    .into()
}

/// Wraps an interactive row so its background fades between `rest` and
/// `hover` instead of snapping. Pressing briefly deepens the fill.
///
/// The wrapped element keeps its own id, listeners and children; `HoverFill`
/// only owns the background, so do not also give the element `.hover(bg)`.
#[derive(IntoElement)]
pub struct HoverFill {
    element: Stateful<Div>,
    key: ElementId,
    rest: Hsla,
    hover: Hsla,
}

impl HoverFill {
    pub fn new(key: impl Into<ElementId>, element: Stateful<Div>, rest: Hsla, hover: Hsla) -> Self {
        Self {
            element,
            key: key.into(),
            rest,
            hover,
        }
    }
}

impl RenderOnce for HoverFill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(
            ElementId::from((self.key.clone(), "hovered")),
            cx,
            |_, _| false,
        );
        let hovered = *state.read(cx);
        let progress = transition(
            (self.key, "hover-fill"),
            if hovered { 1.0_f32 } else { 0.0 },
            motion::hover(),
            window,
            cx,
        );
        let fill = mix(self.rest, self.hover, progress);
        // Pressing briefly deepens the hover fill for tactile feedback.
        let pressed = self.hover.blend(hsla(0.0, 0.0, 0.0, 0.05));

        self.element
            .bg(fill)
            .active(move |s| s.bg(pressed))
            .on_hover(move |is_hovered, _, cx| {
                let is_hovered = *is_hovered;
                state.update(cx, |value, cx| {
                    if *value != is_hovered {
                        *value = is_hovered;
                        cx.notify();
                    }
                });
            })
    }
}

/// Shared click handler of a segmented option.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Visual content of a [`Segmented`] option.
enum SegmentedContent {
    Text(SharedString),
    #[allow(dead_code)]
    Icon(WeftleafIcon),
}

/// One option of a [`Segmented`] control.
struct SegmentedItem {
    content: SegmentedContent,
    tooltip: Option<SharedString>,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

/// Visual density of a [`Segmented`] control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SegmentedSize {
    /// Settings rows and the top bar.
    #[default]
    Regular,
    /// Inline toolbars (preview headers, inspector tabs).
    Compact,
}

/// Segmented control with equal-width options and a thumb that glides to the
/// selection on a spring (and reverses smoothly when clicked mid-travel).
#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    palette: WeftleafPalette,
    items: Vec<SegmentedItem>,
    selected: Option<usize>,
    size: SegmentedSize,
    dimmed: bool,
}

impl Segmented {
    pub fn new(id: impl Into<ElementId>, palette: WeftleafPalette) -> Self {
        Self {
            id: id.into(),
            palette,
            items: Vec::new(),
            selected: None,
            size: SegmentedSize::Regular,
            dimmed: false,
        }
    }

    pub fn compact(mut self) -> Self {
        self.size = SegmentedSize::Compact;
        self
    }

    /// Index of the selected option; `None` hides the thumb.
    pub fn selected(mut self, index: Option<usize>) -> Self {
        self.selected = index;
        self
    }

    /// Dims the whole control (e.g. while the setting it drives is inactive).
    #[allow(dead_code)]
    pub fn dimmed(mut self, dimmed: bool) -> Self {
        self.dimmed = dimmed;
        self
    }

    pub fn item(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.items.push(SegmentedItem {
            content: SegmentedContent::Text(label.into()),
            tooltip: None,
            disabled: false,
            on_click: Some(Rc::new(on_click)),
        });
        self
    }

    /// An icon-only option with a hover tooltip (e.g. view-mode switcher).
    #[allow(dead_code)]
    pub fn icon_item(
        mut self,
        icon: WeftleafIcon,
        tooltip: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.items.push(SegmentedItem {
            content: SegmentedContent::Icon(icon),
            tooltip: Some(tooltip.into()),
            disabled: false,
            on_click: Some(Rc::new(on_click)),
        });
        self
    }

    /// An option that is shown but cannot be chosen.
    pub fn disabled_item(mut self, label: impl Into<SharedString>) -> Self {
        self.items.push(SegmentedItem {
            content: SegmentedContent::Text(label.into()),
            tooltip: None,
            disabled: true,
            on_click: None,
        });
        self
    }

    /// Measures the widest option so every segment shares one width; equal
    /// widths keep the thumb's travel a pure translation.
    fn segment_width(
        &self,
        font_size: Pixels,
        pad_x: f32,
        icon_px: f32,
        window: &Window,
        cx: &App,
    ) -> f32 {
        let family = Theme::global(cx).font_family.clone();
        let widest = self
            .items
            .iter()
            .map(|item| match &item.content {
                SegmentedContent::Text(label) => {
                    let mut run = window.text_style().to_run(label.len());
                    run.font.family = family.clone();
                    run.font.weight = FontWeight::MEDIUM;
                    let shaped =
                        window
                            .text_system()
                            .shape_line(label.clone(), font_size, &[run], None);
                    f32::from(shaped.width)
                }
                SegmentedContent::Icon(_) => icon_px,
            })
            .fold(0.0_f32, f32::max);
        (widest + pad_x * 2.0 + 2.0).ceil()
    }
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        let icon_only = !self.items.is_empty()
            && self
                .items
                .iter()
                .all(|item| matches!(item.content, SegmentedContent::Icon(_)));
        let (font_size, seg_h, pad_x, icon_px) = match (self.size, icon_only) {
            (SegmentedSize::Regular, true) => (12.0_f32, 28.0_f32, 7.0_f32, icon_size::INLINE),
            (SegmentedSize::Compact, true) => (11.5, 22.0, 5.5, 15.0),
            (SegmentedSize::Regular, false) => (12.0, 24.0, 10.0, icon_size::BADGE),
            (SegmentedSize::Compact, false) => (11.5, 20.0, 8.0, 14.0),
        };
        const INSET: f32 = 2.0;
        const GAP: f32 = 2.0;

        let seg_w = if icon_only {
            (icon_px + pad_x * 2.0).ceil()
        } else {
            self.segment_width(px(font_size), pad_x, icon_px, window, cx)
        };
        let thumb_target = self
            .selected
            .filter(|ix| *ix < self.items.len())
            .map(|ix| INSET + ix as f32 * (seg_w + GAP));
        let thumb_x = thumb_target.map(|target| {
            spring(
                (self.id.clone(), "thumb-x"),
                px(target),
                motion::SLIDE,
                window,
                cx,
            )
        });

        let id = self.id.clone();
        let segments = self.items.into_iter().enumerate().map(move |(ix, item)| {
            let selected = Some(ix) == self.selected;
            let mut seg = div()
                .id(ElementId::from((
                    id.clone(),
                    SharedString::from(format!("seg-{ix}")),
                )))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(seg_w))
                .h(px(seg_h))
                .rounded(radius::SM)
                .text_size(px(font_size))
                .whitespace_nowrap();
            let is_icon = matches!(item.content, SegmentedContent::Icon(_));
            seg = match item.content {
                SegmentedContent::Text(label) => seg.child(label),
                SegmentedContent::Icon(icon) => seg.child(sized_icon(icon, icon_px)),
            };
            if let Some(tip) = item.tooltip {
                seg = seg.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
            }
            seg = if selected {
                seg.text_color(if is_icon {
                    p.icon_active
                } else {
                    p.text_primary
                })
                .font_weight(FontWeight::MEDIUM)
            } else if item.disabled {
                seg.text_color(if is_icon { p.icon } else { p.text_secondary })
                    .opacity(0.45)
            } else {
                let rest_color = if is_icon { p.icon } else { p.text_secondary };
                let hover_color = if is_icon {
                    p.icon_hover
                } else {
                    p.text_primary
                };
                seg.text_color(rest_color)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(hover_color))
                    .active(move |s| s.bg(p.text_primary.opacity(0.05)))
            };
            if let Some(handler) = item.on_click.filter(|_| !item.disabled) {
                seg = seg.on_click(move |event, window, cx| handler(event, window, cx));
            }
            seg.into_any_element()
        });

        let mut track = div()
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .p(px(INSET))
            .gap(px(GAP))
            .rounded(radius::MD)
            .bg(p.hover_bg.opacity(if p.is_dark { 1.0 } else { 0.8 }));
        if self.dimmed {
            track = track.opacity(0.55);
        }
        if let Some(x) = thumb_x {
            track = track.child(
                div()
                    .absolute()
                    .top(px(INSET))
                    .left(x)
                    .w(px(seg_w))
                    .h(px(seg_h))
                    .rounded(radius::SM)
                    .bg(p.segment_thumb)
                    .shadow(elevation::thumb(&p)),
            );
        }
        track.children(segments.collect::<Vec<AnyElement>>())
    }
}

/// Absolutely positioned selection indicator that springs to `offset_y` inside a
/// `relative()` list whose rows share one height. Render it before the rows so
/// it paints beneath them.
#[derive(IntoElement)]
pub struct SpringHighlight {
    id: ElementId,
    offset_y: f32,
    height: f32,
    color: Hsla,
}

impl SpringHighlight {
    pub fn new(id: impl Into<ElementId>, offset_y: f32, height: f32, color: Hsla) -> Self {
        Self {
            id: id.into(),
            offset_y,
            height,
            color,
        }
    }
}

impl RenderOnce for SpringHighlight {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let y = spring(
            (self.id, "offset-y"),
            px(self.offset_y),
            motion::SLIDE,
            window,
            cx,
        );
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(y)
            .h(px(self.height))
            .rounded(radius::SM)
            .bg(self.color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn mix_endpoints_match_inputs() {
        let a: Hsla = gpui_kit::rgb(0xFFFFFF).into();
        let b: Hsla = gpui_kit::rgb(0x4F5FD5).into();
        let start = mix(a, b, 0.0).to_rgb();
        let end = mix(a, b, 1.0).to_rgb();
        let (ra, rb) = (a.to_rgb(), b.to_rgb());
        assert!(approx(start.r, ra.r) && approx(start.g, ra.g) && approx(start.b, ra.b));
        assert!(approx(end.r, rb.r) && approx(end.g, rb.g) && approx(end.b, rb.b));
    }

    #[test]
    fn mix_from_transparent_keeps_target_hue_without_dark_fringe() {
        let clear = hsla(0.0, 0.0, 0.0, 0.0);
        let target: Hsla = gpui_kit::rgb(0xE6E9F0).into();
        let half = mix(clear, target, 0.5).to_rgb();
        let t = target.to_rgb();
        assert!(approx(half.r, t.r) && approx(half.g, t.g) && approx(half.b, t.b));
        assert!(approx(half.a, 0.5));
        assert!(approx(mix(clear, clear, 0.5).a, 0.0));
    }

    #[test]
    fn radius_scale_is_monotonic_and_concentric() {
        let scale = [radius::XS, radius::SM, radius::MD, radius::LG, radius::XL];
        assert!(scale.windows(2).all(|w| w[0] < w[1]));
        // A segmented track (MD) with a 2px inset holds SM segments exactly.
        assert_eq!(f32::from(radius::MD) - 2.0, f32::from(radius::SM));
    }
}
