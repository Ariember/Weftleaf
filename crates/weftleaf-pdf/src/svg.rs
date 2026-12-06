//! Vector rendering for the self-contained SVG subset used by MdIcon.

use roxmltree::Node;
use svgtypes::{Align, SimplePathSegment, SimplifyingPathParser};

use crate::canvas::{Canvas, LineCap, LineJoin, PathCmd, StrokeStyle, finite};
use crate::{Color, PdfError, Rect, Result};

#[derive(Clone, Copy)]
enum Paint {
    None,
    CurrentColor,
    Color(Color),
}

impl Paint {
    fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "none" => Ok(Self::None),
            "currentColor" => Ok(Self::CurrentColor),
            value => Ok(Self::Color(parse_color(value)?)),
        }
    }

    fn resolve(self, current: Color, opacity: f32) -> Option<Color> {
        let mut color = match self {
            Self::None => return None,
            Self::CurrentColor => current,
            Self::Color(color) => color,
        };
        color.a *= opacity;
        Some(color)
    }
}

#[derive(Clone)]
struct Style {
    color: Color,
    fill: Paint,
    stroke: Paint,
    fill_opacity: f32,
    stroke_opacity: f32,
    even_odd: bool,
    stroke_style: StrokeStyle,
}

impl Style {
    fn inherit(&self, node: Node<'_, '_>) -> Result<Self> {
        let mut style = self.clone();
        if let Some(value) = property(node, "color")
            && value != "currentColor"
        {
            style.color = parse_color(value)?;
        }
        if let Some(value) = property(node, "fill") {
            style.fill = Paint::parse(value)?;
        }
        if let Some(value) = property(node, "stroke") {
            style.stroke = Paint::parse(value)?;
        }
        if let Some(value) = property(node, "fill-opacity") {
            style.fill_opacity = opacity(value)?;
        }
        if let Some(value) = property(node, "stroke-opacity") {
            style.stroke_opacity = opacity(value)?;
        }
        if let Some(value) = property(node, "fill-rule") {
            style.even_odd = match value {
                "nonzero" => false,
                "evenodd" => true,
                _ => return Err(invalid("unsupported fill-rule")),
            };
        }
        if let Some(value) = property(node, "stroke-width") {
            style.stroke_style.width = length(value)?;
        }
        if let Some(value) = property(node, "stroke-linecap") {
            style.stroke_style.line_cap = match value {
                "butt" => LineCap::Butt,
                "round" => LineCap::Round,
                "square" => LineCap::Square,
                _ => return Err(invalid("unsupported stroke-linecap")),
            };
        }
        if let Some(value) = property(node, "stroke-linejoin") {
            style.stroke_style.line_join = match value {
                "miter" => LineJoin::Miter,
                "round" => LineJoin::Round,
                "bevel" => LineJoin::Bevel,
                _ => return Err(invalid("unsupported stroke-linejoin")),
            };
        }
        if let Some(value) = property(node, "stroke-miterlimit") {
            style.stroke_style.miter_limit = number(value)?;
        }
        if let Some(value) = property(node, "stroke-dasharray") {
            style.stroke_style.dash_array = if value == "none" {
                Vec::new()
            } else {
                numbers(value)?
            };
        }
        if let Some(value) = property(node, "stroke-dashoffset") {
            style.stroke_style.dash_offset = length(value)?;
        }
        style.stroke_style.validate()?;
        Ok(style)
    }
}

pub(crate) fn draw(canvas: &mut Canvas, bytes: &[u8], rect: Rect, color: Color) -> Result<()> {
    rect.validate()?;
    color.validate()?;
    let text = std::str::from_utf8(bytes).map_err(|error| invalid(error.to_string()))?;
    let document = roxmltree::Document::parse(text).map_err(|error| invalid(error.to_string()))?;
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        return Err(invalid("root element must be svg"));
    }
    let view_box = if let Some(value) = root.attribute("viewBox") {
        let values = numbers(value)?;
        let [x, y, width, height] = values.as_slice() else {
            return Err(invalid("viewBox requires four numbers"));
        };
        Rect {
            x: *x,
            y: *y,
            width: *width,
            height: *height,
        }
    } else {
        Rect {
            x: 0.0,
            y: 0.0,
            width: attribute(root, "width", 0.0)?,
            height: attribute(root, "height", 0.0)?,
        }
    };
    view_box.validate()?;
    if view_box.width == 0.0 || view_box.height == 0.0 {
        return Err(invalid("SVG viewport must have positive dimensions"));
    }
    let ratio = root
        .attribute("preserveAspectRatio")
        .map(str::parse::<svgtypes::AspectRatio>)
        .transpose()
        .map_err(|error| invalid(error.to_string()))?
        .unwrap_or_default();
    let mut sx = rect.width / view_box.width;
    let mut sy = rect.height / view_box.height;
    if ratio.align != Align::None {
        let scale = if ratio.slice { sx.max(sy) } else { sx.min(sy) };
        sx = scale;
        sy = scale;
    }
    let align_x = match ratio.align {
        Align::None | Align::XMinYMin | Align::XMinYMid | Align::XMinYMax => 0.0,
        Align::XMidYMin | Align::XMidYMid | Align::XMidYMax => 0.5,
        _ => 1.0,
    };
    let align_y = match ratio.align {
        Align::None | Align::XMinYMin | Align::XMidYMin | Align::XMaxYMin => 0.0,
        Align::XMinYMid | Align::XMidYMid | Align::XMaxYMid => 0.5,
        _ => 1.0,
    };
    let matrix = [
        sx,
        0.0,
        0.0,
        sy,
        rect.x + (rect.width - view_box.width * sx) * align_x - view_box.x * sx,
        rect.y + (rect.height - view_box.height * sy) * align_y - view_box.y * sy,
    ];
    let style = Style {
        color,
        fill: Paint::Color(Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        }),
        stroke: Paint::None,
        fill_opacity: 1.0,
        stroke_opacity: 1.0,
        even_odd: false,
        stroke_style: StrokeStyle::default(),
    };
    canvas.with_clip(rect, |canvas| {
        canvas.with_matrix(matrix, |canvas| draw_node(canvas, root, &style, 0))
    })
}

fn draw_node(canvas: &mut Canvas, node: Node<'_, '_>, parent: &Style, depth: usize) -> Result<()> {
    if depth > 128 {
        return Err(invalid("SVG nesting is too deep"));
    }
    let tag = node.tag_name().name();
    if matches!(tag, "title" | "desc" | "metadata") {
        return Ok(());
    }
    if property(node, "display") == Some("none") {
        return Ok(());
    }
    for effect in [
        "clip-path",
        "mask",
        "filter",
        "vector-effect",
        "marker-start",
        "marker-mid",
        "marker-end",
    ] {
        if property(node, effect).is_some_and(|value| value != "none") {
            return Err(invalid(format!("unsupported SVG property {effect}")));
        }
    }
    // shortcut: group compositing needs PDF transparency groups, add it when icons use opacity.
    if let Some(value) = property(node, "opacity")
        && opacity(value)? != 1.0
    {
        return Err(invalid(
            "opacity requires a transparency group; use fill-opacity and stroke-opacity",
        ));
    }
    let style = parent.inherit(node)?;
    let render = |canvas: &mut Canvas| {
        if tag == "g" || (tag == "svg" && depth == 0) {
            for child in node.children().filter(Node::is_element) {
                draw_node(canvas, child, &style, depth + 1)?;
            }
            return Ok(());
        }
        let path = shape(node)?;
        let fill = style.fill.resolve(style.color, style.fill_opacity);
        let stroke = if style.stroke_style.width == 0.0 {
            None
        } else {
            style
                .stroke
                .resolve(style.color, style.stroke_opacity)
                .map(|color| (color, &style.stroke_style))
        };
        canvas.paint_path(&path, fill, stroke, style.even_odd)
    };
    if let Some(value) = node.attribute("transform") {
        let t: svgtypes::Transform = value
            .parse()
            .map_err(|error: svgtypes::Error| invalid(error.to_string()))?;
        canvas.with_matrix(
            [
                scalar(t.a)?,
                scalar(t.b)?,
                scalar(t.c)?,
                scalar(t.d)?,
                scalar(t.e)?,
                scalar(t.f)?,
            ],
            render,
        )
    } else {
        render(canvas)
    }
}

fn shape(node: Node<'_, '_>) -> Result<Vec<PathCmd>> {
    match node.tag_name().name() {
        "path" => parse_path(node.attribute("d").unwrap_or("")),
        "rect" => {
            let x = attribute(node, "x", 0.0)?;
            let y = attribute(node, "y", 0.0)?;
            let width = attribute(node, "width", 0.0)?;
            let height = attribute(node, "height", 0.0)?;
            Rect {
                x,
                y,
                width,
                height,
            }
            .validate()?;
            let rx = attribute(node, "rx", attribute(node, "ry", 0.0)?)?;
            let ry = attribute(node, "ry", rx)?;
            if rx < 0.0 || ry < 0.0 {
                return Err(invalid("negative rectangle radius"));
            }
            if width == 0.0 || height == 0.0 {
                return Ok(Vec::new());
            }
            let rx = rx.min(width / 2.0);
            let ry = ry.min(height / 2.0);
            let right = x + width;
            let bottom = y + height;
            parse_path(&format!(
                "M {} {y} H {} A {rx} {ry} 0 0 1 {right} {} V {} A {rx} {ry} 0 0 1 {} {bottom} H {} A {rx} {ry} 0 0 1 {x} {} V {} A {rx} {ry} 0 0 1 {} {y} Z",
                x + rx,
                right - rx,
                y + ry,
                bottom - ry,
                right - rx,
                x + rx,
                bottom - ry,
                y + ry,
                x + rx
            ))
        }
        "circle" | "ellipse" => {
            let cx = attribute(node, "cx", 0.0)?;
            let cy = attribute(node, "cy", 0.0)?;
            let (rx, ry) = if node.tag_name().name() == "circle" {
                let radius = attribute(node, "r", 0.0)?;
                (radius, radius)
            } else {
                (attribute(node, "rx", 0.0)?, attribute(node, "ry", 0.0)?)
            };
            if rx < 0.0 || ry < 0.0 {
                return Err(invalid("negative ellipse radius"));
            }
            finite(&[cx - rx, cx + rx, cy - ry, cy + ry])?;
            if rx == 0.0 || ry == 0.0 {
                return Ok(Vec::new());
            }
            parse_path(&format!(
                "M {} {cy} A {rx} {ry} 0 1 1 {} {cy} A {rx} {ry} 0 1 1 {} {cy} Z",
                cx + rx,
                cx - rx,
                cx + rx
            ))
        }
        "line" => Ok(vec![
            PathCmd::MoveTo(attribute(node, "x1", 0.0)?, attribute(node, "y1", 0.0)?),
            PathCmd::LineTo(attribute(node, "x2", 0.0)?, attribute(node, "y2", 0.0)?),
        ]),
        "polyline" | "polygon" => {
            let points = numbers(node.attribute("points").unwrap_or(""))?;
            let (pairs, remainder) = points.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(invalid("points requires coordinate pairs"));
            }
            let mut path: Vec<_> = pairs
                .iter()
                .enumerate()
                .map(|(index, p)| {
                    if index == 0 {
                        PathCmd::MoveTo(p[0], p[1])
                    } else {
                        PathCmd::LineTo(p[0], p[1])
                    }
                })
                .collect();
            if !path.is_empty() && node.tag_name().name() == "polygon" {
                path.push(PathCmd::Close);
            }
            Ok(path)
        }
        tag => Err(invalid(format!("unsupported SVG element {tag}"))),
    }
}

fn parse_path(data: &str) -> Result<Vec<PathCmd>> {
    // The simplifier consumes arc parameters before producing control points.
    for segment in svgtypes::PathParser::from(data) {
        if let svgtypes::PathSegment::EllipticalArc {
            rx,
            ry,
            x_axis_rotation,
            x,
            y,
            ..
        } = segment.map_err(|error| invalid(error.to_string()))?
        {
            for value in [rx, ry, x_axis_rotation, x, y] {
                scalar(value)?;
            }
        }
    }
    SimplifyingPathParser::from(data)
        .map(|segment| {
            Ok(match segment.map_err(|error| invalid(error.to_string()))? {
                SimplePathSegment::MoveTo { x, y } => PathCmd::MoveTo(scalar(x)?, scalar(y)?),
                SimplePathSegment::LineTo { x, y } => PathCmd::LineTo(scalar(x)?, scalar(y)?),
                SimplePathSegment::Quadratic { x1, y1, x, y } => PathCmd::QuadTo {
                    ctrl_x: scalar(x1)?,
                    ctrl_y: scalar(y1)?,
                    to_x: scalar(x)?,
                    to_y: scalar(y)?,
                },
                SimplePathSegment::CurveTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => PathCmd::CubicTo {
                    ctrl1_x: scalar(x1)?,
                    ctrl1_y: scalar(y1)?,
                    ctrl2_x: scalar(x2)?,
                    ctrl2_y: scalar(y2)?,
                    to_x: scalar(x)?,
                    to_y: scalar(y)?,
                },
                SimplePathSegment::ClosePath => PathCmd::Close,
            })
        })
        .collect()
}

fn property<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute("style")
        .and_then(|style| {
            style
                .split(';')
                .rev()
                .filter_map(|entry| entry.split_once(':'))
                .find(|(key, _)| key.trim() == name)
                .map(|(_, value)| value.trim())
        })
        .or_else(|| node.attribute(name))
        .filter(|value| *value != "inherit")
}

fn parse_color(value: &str) -> Result<Color> {
    let color: svgtypes::Color = value
        .parse()
        .map_err(|error: svgtypes::Error| invalid(error.to_string()))?;
    Ok(Color {
        r: f32::from(color.red) / 255.0,
        g: f32::from(color.green) / 255.0,
        b: f32::from(color.blue) / 255.0,
        a: f32::from(color.alpha) / 255.0,
    })
}

fn scalar(value: f64) -> Result<f32> {
    let value = value as f32;
    finite(&[value])?;
    Ok(value)
}

fn number(value: &str) -> Result<f32> {
    let value: svgtypes::Number = value
        .parse()
        .map_err(|error: svgtypes::Error| invalid(error.to_string()))?;
    scalar(value.0)
}

fn numbers(value: &str) -> Result<Vec<f32>> {
    svgtypes::NumberListParser::from(value)
        .map(|value| scalar(value.map_err(|error| invalid(error.to_string()))?))
        .collect()
}

fn length(value: &str) -> Result<f32> {
    let length: svgtypes::Length = value
        .parse()
        .map_err(|error: svgtypes::Error| invalid(error.to_string()))?;
    if !matches!(
        length.unit,
        svgtypes::LengthUnit::None | svgtypes::LengthUnit::Px
    ) {
        return Err(invalid("icon lengths must use pixels or user units"));
    }
    scalar(length.number)
}

fn attribute(node: Node<'_, '_>, name: &str, default: f32) -> Result<f32> {
    node.attribute(name)
        .map(length)
        .transpose()
        .map(|value| value.unwrap_or(default))
}

fn opacity(value: &str) -> Result<f32> {
    let value = number(value)?;
    if !(0.0..=1.0).contains(&value) {
        return Err(invalid("opacity must be between zero and one"));
    }
    Ok(value)
}

fn invalid(message: impl std::fmt::Display) -> PdfError {
    PdfError::Invalid(format!("invalid SVG: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Op;

    fn rect() -> Rect {
        Rect {
            x: 10.0,
            y: 20.0,
            width: 48.0,
            height: 24.0,
        }
    }
    fn color() -> Color {
        Color {
            r: 0.2,
            g: 0.4,
            b: 0.6,
            a: 0.5,
        }
    }
    fn raw(canvas: &Canvas) -> String {
        canvas
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Raw(raw) => Some(raw.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn every_actual_markdown_icon_renders_as_vectors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../weftleaf-markdown/src/icons.rs");
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "Skipping workspace icon fixtures because {} is absent",
                    path.display()
                );
                return;
            }
            Err(error) => panic!("cannot read {}: {error}", path.display()),
        };
        let icons: Vec<_> = source
            .split("=> br#\"")
            .skip(1)
            .map(|part| part.split("\"#").next().unwrap())
            .collect();
        let variants = source
            .split_once("pub enum MdIcon {")
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0;
        let count = variants
            .lines()
            .filter(|line| line.trim().ends_with(','))
            .count();
        assert_eq!(
            icons.len(),
            count,
            "every MdIcon must supply an SVG fixture"
        );
        assert!(count > 0);
        for (index, svg) in icons.iter().enumerate() {
            let mut canvas = Canvas::default();
            draw(&mut canvas, svg.as_bytes(), rect(), color())
                .unwrap_or_else(|error| panic!("icon {index}: {error}"));
            assert!(
                canvas.ops.iter().any(|op| matches!(op, Op::Alpha(..))),
                "icon {index}"
            );
            assert!(raw(&canvas).contains(" c\n") || raw(&canvas).contains(" l\n"));
            assert!(raw(&canvas).contains("0.2 0.4 0.6 RG"));
            assert!(!canvas.ops.iter().any(|op| matches!(op, Op::Image(..))));
        }
    }

    #[test]
    fn relative_shorthand_quadratics_and_arcs_are_normalized() {
        let path =
            parse_path("m1 2 3 4 h5 v6 q3 6 6 0 t6 0 c1 2 3 4 5 6 s3 4 5 6 a4 5 30 0 1 8 9 z")
                .unwrap();
        assert_eq!(path[0], PathCmd::MoveTo(1.0, 2.0));
        assert_eq!(path[1], PathCmd::LineTo(4.0, 6.0));
        assert_eq!(path[2], PathCmd::LineTo(9.0, 6.0));
        assert_eq!(path[3], PathCmd::LineTo(9.0, 12.0));
        assert_eq!(
            path[5],
            PathCmd::QuadTo {
                ctrl_x: 18.0,
                ctrl_y: 6.0,
                to_x: 21.0,
                to_y: 12.0
            }
        );
        assert!(
            path.iter()
                .filter(|cmd| matches!(cmd, PathCmd::CubicTo { .. }))
                .count()
                >= 3
        );
        assert_eq!(path.last(), Some(&PathCmd::Close));
    }

    #[test]
    fn viewbox_inherited_style_alpha_and_nested_transforms() {
        let mut canvas = Canvas::default();
        draw(&mut canvas, br#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><g transform="translate(2 3)" fill="currentColor" fill-opacity="0.2"><path d="M0 0h4v4z"/><circle cx="8" cy="8" r="2" style="fill:none;stroke-linecap:round"/></g></svg>"#, rect(), color()).unwrap();
        let raw = raw(&canvas);
        assert!(raw.contains("1 0 0 1 22 20 cm"));
        assert!(raw.contains("1 0 0 1 2 3 cm"));
        assert!(canvas.ops.iter().any(|op| matches!(op, Op::Alpha(fill, stroke) if (*fill - 0.1).abs() < 1e-6 && *stroke == 0.5)));
        assert!(raw.contains("1 J"));
    }

    #[test]
    fn evenodd_dash_and_nonuniform_viewbox() {
        let mut canvas = Canvas::default();
        draw(&mut canvas, br#"<svg viewBox="0 0 24 24" preserveAspectRatio="none"><path d="M0 0h20v20z M5 5h10v10z" fill-rule="evenodd" stroke="red" stroke-dasharray="2,3" stroke-dashoffset="-1"/></svg>"#, rect(), color()).unwrap();
        let raw = raw(&canvas);
        assert!(raw.contains("2 0 0 1 10 20 cm"));
        assert!(raw.contains("[2 3] -1 d"));
        assert!(raw.contains("B*"));
    }

    #[test]
    fn invalid_svg_is_atomic() {
        for invalid_svg in [
            "<svg viewBox='0 0 24 24'><path d='M0 0L1'/></svg>",
            "<svg viewBox='0 0 24 24'><circle r='-1'/></svg>",
            "<svg viewBox='0 0 24 24'><path d='M0 0L1e100 2'/></svg>",
            "<svg viewBox='0 0 24 24'><path d='M0 0A1e100 1e100 0 0 1 2 2'/></svg>",
            "<svg viewBox='0 0 24 24'><path d='M0 0L1 2' stroke='red'/><text>unsupported</text></svg>",
            "<svg viewBox='0 0 24 24'><g opacity='0.5'><circle r='3'/></g></svg>",
            "<svg viewBox='0 0 0 24'/>",
            "<svg viewBox='0 0 24 24'><path d='M0 0' stroke-opacity='NaN'/></svg>",
        ] {
            let mut canvas = Canvas::default();
            assert!(
                draw(&mut canvas, invalid_svg.as_bytes(), rect(), color()).is_err(),
                "{invalid_svg}"
            );
            assert!(canvas.ops.is_empty());
        }
    }
}
