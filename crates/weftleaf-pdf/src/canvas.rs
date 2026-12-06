//! Recording canvas in top-down CSS pixel coordinates.

use crate::{Color, CornerRadii, ImageId, PdfError, Point, Rect, Result, ShapedLine, num};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo {
        ctrl_x: f32,
        ctrl_y: f32,
        to_x: f32,
        to_y: f32,
    },
    CubicTo {
        ctrl1_x: f32,
        ctrl1_y: f32,
        ctrl2_x: f32,
        ctrl2_y: f32,
        to_x: f32,
        to_y: f32,
    },
    Close,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    pub width: f32,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
    pub miter_limit: f32,
    pub dash_array: Vec<f32>,
    pub dash_offset: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Vec::new(),
            dash_offset: 0.0,
        }
    }
}

impl StrokeStyle {
    /// Uses the default stroke settings with a repeating on/off dash pattern.
    pub fn dashed(on: f32, off: f32) -> Self {
        Self {
            dash_array: vec![on, off],
            ..Self::default()
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        finite(&[self.width, self.miter_limit, self.dash_offset])?;
        finite(&self.dash_array)?;
        if self.width < 0.0
            || self.miter_limit < 1.0
            || self.dash_array.iter().any(|v| *v < 0.0)
            || (!self.dash_array.is_empty() && self.dash_array.iter().all(|v| *v == 0.0))
        {
            return Err(PdfError::Invalid("invalid stroke style".into()));
        }
        Ok(())
    }

    fn operators(&self) -> String {
        let cap = match self.line_cap {
            LineCap::Butt => 0,
            LineCap::Round => 1,
            LineCap::Square => 2,
        };
        let join = match self.line_join {
            LineJoin::Miter => 0,
            LineJoin::Round => 1,
            LineJoin::Bevel => 2,
        };
        let dash = self
            .dash_array
            .iter()
            .map(|v| num(*v))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "{} w\n{cap} J\n{join} j\n{} M\n[{dash}] {} d\n",
            num(self.width),
            num(self.miter_limit),
            num(self.dash_offset)
        )
    }
}

pub(crate) enum Op {
    Raw(String),
    Text(Point, ShapedLine),
    Image(ImageId, Rect),
    Alpha(f32, f32),
    ActualText(String),
}

#[derive(Default)]
pub struct Canvas {
    pub(crate) ops: Vec<Op>,
}

impl Canvas {
    pub fn fill_rect(&mut self, rect: Rect, color: Color) -> Result<()> {
        self.fill_rounded_rect(rect, CornerRadii::all(0.0), color)
    }

    pub fn stroke_rect(&mut self, rect: Rect, color: Color, width: f32) -> Result<()> {
        self.stroke_rounded_rect(rect, CornerRadii::all(0.0), color, width)
    }

    pub fn fill_rounded_rect(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        color: Color,
    ) -> Result<()> {
        self.fill_path(&rounded_rect(rect, radii)?, color)
    }

    pub fn stroke_rounded_rect(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        color: Color,
        width: f32,
    ) -> Result<()> {
        self.stroke_path(
            &rounded_rect(rect, radii)?,
            color,
            &StrokeStyle {
                width,
                ..Default::default()
            },
        )
    }

    /// Draws a border inside the rectangle's top edge.
    pub fn border_top(&mut self, rect: Rect, color: Color, width: f32) -> Result<()> {
        validate_border(rect, width)?;
        self.fill_rect(
            Rect {
                height: width.min(rect.height),
                ..rect
            },
            color,
        )
    }

    /// Draws a border inside the rectangle's bottom edge.
    pub fn border_bottom(&mut self, rect: Rect, color: Color, width: f32) -> Result<()> {
        validate_border(rect, width)?;
        let height = width.min(rect.height);
        self.fill_rect(
            Rect {
                y: rect.y + rect.height - height,
                height,
                ..rect
            },
            color,
        )
    }

    /// Draws a border inside the rectangle's left edge.
    pub fn border_left(&mut self, rect: Rect, color: Color, width: f32) -> Result<()> {
        validate_border(rect, width)?;
        self.fill_rect(
            Rect {
                width: width.min(rect.width),
                ..rect
            },
            color,
        )
    }

    pub fn fill_path(&mut self, path: &[PathCmd], color: Color) -> Result<()> {
        self.paint_path(path, Some(color), None, false)
    }

    pub fn stroke_path(
        &mut self,
        path: &[PathCmd],
        color: Color,
        style: &StrokeStyle,
    ) -> Result<()> {
        self.paint_path(path, None, Some((color, style)), false)
    }

    pub fn line(&mut self, a: Point, b: Point, color: Color, style: &StrokeStyle) -> Result<()> {
        self.stroke_path(
            &[PathCmd::MoveTo(a.x, a.y), PathCmd::LineTo(b.x, b.y)],
            color,
            style,
        )
    }

    pub(crate) fn paint_path(
        &mut self,
        path: &[PathCmd],
        fill: Option<Color>,
        stroke: Option<(Color, &StrokeStyle)>,
        even_odd: bool,
    ) -> Result<()> {
        let path = path_operators(path)?;
        let mut raw = String::new();
        if let Some(color) = fill {
            color.validate()?;
            operator(&mut raw, &[color.r, color.g, color.b], "rg")?;
        }
        if let Some((color, style)) = stroke {
            color.validate()?;
            style.validate()?;
            operator(&mut raw, &[color.r, color.g, color.b], "RG")?;
            raw.push_str(&style.operators());
        }
        if path.is_empty() || (fill.is_none() && stroke.is_none()) {
            return Ok(());
        }
        raw.push_str(&path);
        raw.push_str(match (fill.is_some(), stroke.is_some(), even_odd) {
            (true, true, true) => "B*\nQ",
            (true, true, false) => "B\nQ",
            (true, false, true) => "f*\nQ",
            (true, false, false) => "f\nQ",
            _ => "S\nQ",
        });
        self.ops.push(Op::Raw("q".into()));
        self.ops.push(Op::Alpha(
            fill.map_or(1.0, |v| v.a),
            stroke.map_or(1.0, |v| v.0.a),
        ));
        self.ops.push(Op::Raw(raw));
        Ok(())
    }

    /// Records a cloned shaped line at the supplied top-down baseline origin.
    pub fn text(&mut self, origin: Point, line: &ShapedLine) -> Result<()> {
        let metrics = line.metrics();
        finite(&[
            origin.x,
            origin.y,
            origin.x + metrics.width,
            origin.y - metrics.ascent,
            origin.y + metrics.descent,
            origin.y + line.size_px * 0.09,
            origin.y - line.size_px * 0.28,
        ])?;
        for glyph in line.glyphs.iter() {
            finite(&[
                origin.x + glyph.x,
                origin.y + glyph.y,
                origin.x + glyph.x + glyph.advance,
            ])?;
        }
        self.ops.push(Op::Text(origin, line.clone()));
        Ok(())
    }

    pub fn image(&mut self, image: ImageId, rect: Rect, radius: f32) -> Result<()> {
        let clip = path_operators(&rounded_rect(rect, CornerRadii::all(radius))?)?;
        if radius == 0.0 {
            self.ops.push(Op::Image(image, rect));
        } else {
            self.ops.push(Op::Raw(format!("q\n{clip}W n")));
            self.ops.push(Op::Image(image, rect));
            self.ops.push(Op::Raw("Q".into()));
        }
        Ok(())
    }

    /// Fits an embedded SVG icon into `rect`, using `color` for currentColor.
    pub fn svg_icon(&mut self, svg: &[u8], rect: Rect, color: Color) -> Result<()> {
        crate::svg::draw(self, svg, rect, color)
    }

    /// Scales local coordinates, then translates them in the parent coordinate space.
    pub fn with_transform<T>(
        &mut self,
        tx: f32,
        ty: f32,
        scale_x: f32,
        scale_y: f32,
        draw: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.with_matrix([scale_x, 0.0, 0.0, scale_y, tx, ty], draw)
    }

    /// Applies a PDF-order affine matrix `[a, b, c, d, e, f]` in CSS pixels.
    pub fn with_matrix<T>(
        &mut self,
        matrix: [f32; 6],
        draw: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let mut raw = String::from("q\n");
        operator(&mut raw, &matrix, "cm")?;
        self.scoped(Op::Raw(raw), "Q", draw)
    }

    pub fn with_clip<T>(
        &mut self,
        rect: Rect,
        draw: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.with_rounded_clip(rect, CornerRadii::all(0.0), draw)
    }

    pub fn with_rounded_clip<T>(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        draw: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let path = path_operators(&rounded_rect(rect, radii)?)?;
        self.scoped(Op::Raw(format!("q\n{path}W n")), "Q", draw)
    }

    /// Supplies accessible replacement text for all drawing in this scope.
    pub fn with_actual_text<T>(
        &mut self,
        text: &str,
        draw: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.scoped(Op::ActualText(text.to_owned()), "EMC", draw)
    }

    fn scoped<T>(
        &mut self,
        open: Op,
        close: &str,
        draw: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let start = self.ops.len();
        self.ops.push(open);
        match draw(self) {
            Ok(value) => {
                self.ops.push(Op::Raw(close.into()));
                Ok(value)
            }
            Err(error) => {
                self.ops.truncate(start);
                Err(error)
            }
        }
    }
}

pub(crate) fn finite(values: &[f32]) -> Result<()> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(PdfError::Invalid("geometry must be finite".into()))
    }
}

fn validate_border(rect: Rect, width: f32) -> Result<()> {
    rect.validate()?;
    finite(&[width])?;
    if width < 0.0 {
        return Err(PdfError::Invalid("border width must be nonnegative".into()));
    }
    Ok(())
}

pub(crate) fn rounded_rect(rect: Rect, radii: CornerRadii) -> Result<Vec<PathCmd>> {
    rect.validate()?;
    let x = rect.x;
    let y = rect.y;
    let right = x + rect.width;
    let bottom = y + rect.height;
    let mut radii = [radii.tl, radii.tr, radii.br, radii.bl];
    finite(&radii)?;
    finite(&[right, bottom])?;
    if radii.iter().any(|v| *v < 0.0) {
        return Err(PdfError::Invalid("corner radii must be nonnegative".into()));
    }
    let mut scale = 1.0_f64;
    for (edge, first, second) in [
        (rect.width, radii[0], radii[1]),
        (rect.width, radii[3], radii[2]),
        (rect.height, radii[0], radii[3]),
        (rect.height, radii[1], radii[2]),
    ] {
        let sum = f64::from(first) + f64::from(second);
        if sum > 0.0 {
            scale = scale.min(f64::from(edge) / sum);
        }
    }
    for radius in &mut radii {
        *radius = (f64::from(*radius) * scale) as f32;
    }
    let [tl, tr, br, bl] = radii;
    let k = 0.552_284_8;
    Ok(vec![
        PathCmd::MoveTo(x + tl, y),
        PathCmd::LineTo(right - tr, y),
        PathCmd::CubicTo {
            ctrl1_x: right - tr + tr * k,
            ctrl1_y: y,
            ctrl2_x: right,
            ctrl2_y: y + tr - tr * k,
            to_x: right,
            to_y: y + tr,
        },
        PathCmd::LineTo(right, bottom - br),
        PathCmd::CubicTo {
            ctrl1_x: right,
            ctrl1_y: bottom - br + br * k,
            ctrl2_x: right - br + br * k,
            ctrl2_y: bottom,
            to_x: right - br,
            to_y: bottom,
        },
        PathCmd::LineTo(x + bl, bottom),
        PathCmd::CubicTo {
            ctrl1_x: x + bl - bl * k,
            ctrl1_y: bottom,
            ctrl2_x: x,
            ctrl2_y: bottom - bl + bl * k,
            to_x: x,
            to_y: bottom - bl,
        },
        PathCmd::LineTo(x, y + tl),
        PathCmd::CubicTo {
            ctrl1_x: x,
            ctrl1_y: y + tl - tl * k,
            ctrl2_x: x + tl - tl * k,
            ctrl2_y: y,
            to_x: x + tl,
            to_y: y,
        },
        PathCmd::Close,
    ])
}

fn operator(output: &mut String, values: &[f32], op: &str) -> Result<()> {
    finite(values)?;
    for value in values {
        output.push_str(&num(*value));
        output.push(' ');
    }
    output.push_str(op);
    output.push('\n');
    Ok(())
}

fn path_operators(path: &[PathCmd]) -> Result<String> {
    let mut output = String::new();
    let mut current = None;
    let mut start = (0.0, 0.0);
    for command in path {
        if current.is_none() && !matches!(command, PathCmd::MoveTo(..)) {
            return Err(PdfError::Invalid("path must start with MoveTo".into()));
        }
        match *command {
            PathCmd::MoveTo(x, y) => {
                operator(&mut output, &[x, y], "m")?;
                start = (x, y);
                current = Some((x, y));
            }
            PathCmd::LineTo(x, y) => {
                operator(&mut output, &[x, y], "l")?;
                current = Some((x, y));
            }
            PathCmd::QuadTo {
                ctrl_x,
                ctrl_y,
                to_x,
                to_y,
            } => {
                finite(&[ctrl_x, ctrl_y, to_x, to_y])?;
                let (x, y) = current
                    .ok_or_else(|| PdfError::Invalid("quadratic has no current point".into()))?;
                // Weighted f64 sums avoid intermediate overflow for finite f32 control points.
                let blend = |a: f32, b: f32| ((f64::from(a) + 2.0 * f64::from(b)) / 3.0) as f32;
                operator(
                    &mut output,
                    &[
                        blend(x, ctrl_x),
                        blend(y, ctrl_y),
                        blend(to_x, ctrl_x),
                        blend(to_y, ctrl_y),
                        to_x,
                        to_y,
                    ],
                    "c",
                )?;
                current = Some((to_x, to_y));
            }
            PathCmd::CubicTo {
                ctrl1_x,
                ctrl1_y,
                ctrl2_x,
                ctrl2_y,
                to_x,
                to_y,
            } => {
                operator(
                    &mut output,
                    &[ctrl1_x, ctrl1_y, ctrl2_x, ctrl2_y, to_x, to_y],
                    "c",
                )?;
                current = Some((to_x, to_y));
            }
            PathCmd::Close => {
                output.push_str("h\n");
                current = Some(start);
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color() -> Color {
        Color {
            r: 0.2,
            g: 0.4,
            b: 0.6,
            a: 0.5,
        }
    }
    fn rect() -> Rect {
        Rect {
            x: 10.0,
            y: 20.0,
            width: 80.0,
            height: 40.0,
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
    fn top_down_geometry_and_stroke_settings() {
        let mut canvas = Canvas::default();
        canvas
            .stroke_path(
                &[PathCmd::MoveTo(4.0, 8.0), PathCmd::LineTo(20.0, 12.0)],
                color(),
                &StrokeStyle {
                    width: 2.0,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Bevel,
                    dash_array: vec![3.0, 2.0],
                    dash_offset: -1.0,
                    ..Default::default()
                },
            )
            .unwrap();
        let raw = raw(&canvas);
        assert!(raw.contains("4 8 m\n20 12 l"));
        assert!(raw.contains("2 w\n1 J\n2 j\n4 M\n[3 2] -1 d"));
        assert!(matches!(canvas.ops[1], Op::Alpha(1.0, 0.5)));
    }

    #[test]
    fn quadratic_conversion_and_close_restore_current_point() {
        let raw = path_operators(&[
            PathCmd::MoveTo(0.0, 0.0),
            PathCmd::LineTo(9.0, 9.0),
            PathCmd::Close,
            PathCmd::QuadTo {
                ctrl_x: 3.0,
                ctrl_y: 6.0,
                to_x: 6.0,
                to_y: 0.0,
            },
        ])
        .unwrap();
        assert!(raw.ends_with("h\n2 4 4 4 6 0 c\n"));
    }

    #[test]
    fn radii_scale_together_and_borders_are_inside() {
        let path = rounded_rect(
            rect(),
            CornerRadii {
                tl: 80.0,
                tr: 40.0,
                br: 0.0,
                bl: 0.0,
            },
        )
        .unwrap();
        assert_eq!(path[0], PathCmd::MoveTo(50.0, 20.0));
        assert_eq!(path[1], PathCmd::LineTo(70.0, 20.0));
        let mut canvas = Canvas::default();
        canvas.border_bottom(rect(), color(), 3.0).unwrap();
        assert!(raw(&canvas).contains("10 57 m"));
        canvas.border_left(rect(), color(), 2.0).unwrap();
        assert!(raw(&canvas).contains("12 20 l"));
    }

    #[test]
    fn nested_scopes_balance_and_errors_roll_back() {
        let mut canvas = Canvas::default();
        canvas
            .with_actual_text("数学", |canvas| {
                canvas.with_transform(8.0, 9.0, 1.0, 1.0, |canvas| {
                    canvas.with_clip(rect(), |canvas| canvas.fill_rect(rect(), color()))
                })
            })
            .unwrap();
        assert!(matches!(&canvas.ops[0], Op::ActualText(text) if text == "数学"));
        assert!(raw(&canvas).ends_with("Q\nQ\nQ\nEMC"));
        assert!(raw(&canvas).contains("1 0 0 1 8 9 cm"));
        let count = canvas.ops.len();
        let result: Result<()> = canvas.with_clip(rect(), |canvas| {
            canvas.fill_rect(rect(), color())?;
            Err(PdfError::Invalid("failed drawing".into()))
        });
        assert!(result.is_err());
        assert_eq!(canvas.ops.len(), count);
    }

    #[test]
    fn convenience_methods_record_radii_dash_and_transform() {
        let mut canvas = Canvas::default();
        let radii = CornerRadii {
            tl: 1.0,
            tr: 2.0,
            br: 3.0,
            bl: 4.0,
        };
        canvas
            .with_transform(4.0, 5.0, 2.0, -3.0, |canvas| {
                canvas.with_rounded_clip(rect(), radii, |canvas| {
                    canvas.fill_rounded_rect(rect(), radii, color())?;
                    canvas.stroke_rounded_rect(rect(), radii, color(), 2.0)?;
                    canvas.line(
                        Point { x: 1.0, y: 2.0 },
                        Point { x: 3.0, y: 4.0 },
                        color(),
                        &StrokeStyle::dashed(3.0, 2.0),
                    )
                })
            })
            .unwrap();
        let raw = raw(&canvas);
        assert!(raw.contains("2 0 0 -3 4 5 cm"));
        assert!(raw.contains("11 20 m\n88 20 l"));
        assert!(raw.contains("[3 2] 0 d"));
        assert!(raw.contains("1 2 m\n3 4 l"));
    }

    #[test]
    fn image_clip_keeps_the_original_rectangle_for_the_writer() {
        let mut document = crate::PdfDocument::new(Default::default());
        let id = document.register_rgba(vec![255, 0, 0, 255], 1, 1).unwrap();
        let mut canvas = Canvas::default();
        canvas.image(id, rect(), 4.0).unwrap();
        assert!(
            matches!(&canvas.ops[0], Op::Raw(raw) if raw.starts_with("q\n14 20 m") && raw.ends_with("W n"))
        );
        assert!(
            matches!(&canvas.ops[1], Op::Image(image, bounds) if *image == id && *bounds == rect())
        );
        assert!(matches!(&canvas.ops[2], Op::Raw(raw) if raw == "Q"));
        assert!(canvas.image(id, rect(), f32::NAN).is_err());
        assert_eq!(canvas.ops.len(), 3);
        canvas.image(id, rect(), 0.0).unwrap();
        assert!(matches!(&canvas.ops[3], Op::Image(..)));
    }

    #[test]
    fn text_is_cloned_and_invalid_origins_are_rejected() {
        let book = crate::FontBook::empty();
        let mut line = book
            .shape_one(
                crate::TextSpan {
                    text: "",
                    family: "sans-serif",
                    fallbacks: &[],
                    weight: 400,
                    italic: false,
                    color: color(),
                    background: None,
                    underline: false,
                    strikethrough: false,
                },
                16.0,
            )
            .unwrap();
        let origin = Point { x: 10.0, y: 20.0 };
        let mut canvas = Canvas::default();
        canvas.text(origin, &line).unwrap();
        line.text = "changed after recording".into();
        assert!(
            matches!(&canvas.ops[0], Op::Text(point, stored) if *point == origin && stored.text.is_empty())
        );
        assert!(
            canvas
                .text(
                    Point {
                        x: f32::NAN,
                        y: 0.0
                    },
                    &line
                )
                .is_err()
        );
        assert_eq!(canvas.ops.len(), 1);
    }

    #[test]
    fn invalid_input_never_records_partial_paint() {
        let mut canvas = Canvas::default();
        assert!(
            canvas
                .fill_path(&[PathCmd::LineTo(1.0, 2.0)], color())
                .is_err()
        );
        assert!(
            canvas
                .fill_rect(
                    Rect {
                        x: f32::NAN,
                        ..rect()
                    },
                    color()
                )
                .is_err()
        );
        assert!(
            canvas
                .fill_rect(
                    Rect {
                        x: f32::MAX,
                        width: f32::MAX,
                        ..rect()
                    },
                    color()
                )
                .is_err()
        );
        assert!(
            canvas
                .fill_rounded_rect(rect(), CornerRadii::all(-1.0), color())
                .is_err()
        );
        assert!(
            canvas
                .fill_rect(rect(), Color { a: 2.0, ..color() })
                .is_err()
        );
        assert!(
            canvas
                .stroke_path(
                    &[PathCmd::MoveTo(0.0, 0.0)],
                    color(),
                    &StrokeStyle {
                        dash_array: vec![0.0],
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(canvas.with_matrix([f32::INFINITY; 6], |_| Ok(())).is_err());
        assert!(canvas.ops.is_empty());
    }
}
