//! High-fidelity Markdown-to-PDF layout and pagination engine.
//!
//! Renders [`MarkdownDocument`] using the exact same [`MarkdownTheme`], TeX math box engine
//! ([`crate::latex::layout_math_with`]), 8-type Mermaid diagram engine
//! ([`crate::mermaid::layout_mermaid_with`]), CJK Kinsoku inline flow
//! ([`crate::inline_flow::compute_inline_flow_with`]), table column solver
//! ([`crate::table::measure_table_column_widths_with`]), syntax lexer
//! ([`crate::syntax::highlight_code`]), and embedded [`MdIcon`] SVGs as the live GPUI preview.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;

use gpui_kit::{FontWeight, Hsla};
use weftleaf_pdf::{
    Canvas, Color, CornerRadii, DocumentMetadata, FontBook, ImageId, LineCap, LineJoin, LinkTarget,
    PageId, PathCmd as PdfPathCmd, PdfDocument, PdfError, Point, Rect, Result as PdfResult,
    ShapedLine as PdfShapedLine, StrokeStyle, TextSpan,
};

use crate::icons::MdIcon;
use crate::inline_flow::{
    FlowAlign, FlowLayout, InlineAction, PlacedKind, VisualLine, body_font_spec,
    compute_inline_flow_with, mono_font_spec,
};
use crate::latex::{
    MathBox, MathDrawOp, MathStyle, PathCmd as MathPathCmd, layout_math_with, parse_latex,
};
use crate::mermaid::{
    CanvasOp, DrawCmd, MermaidCanvas, MermaidDisplayMode, layout_mermaid_with, parse_mermaid,
};
use crate::parser::{
    Block, FootnoteDef, Frontmatter, FrontmatterValue, Inline, ListItem, MarkdownDocument,
    TableAlign,
};
use crate::render::{callout_icon, extract_media_inlines, has_visible_non_media};
use crate::syntax::{Language, TokenKind, highlight_code};
use crate::table::{TABLE_CELL_PAD_X, measure_table_column_widths_with};
use crate::text_shaper::{FontSpec, LineMetrics, TextRunSpec, TextShaper};
use crate::theme::MarkdownTheme;

/// Maximum single-page height in 96-DPI logical pixels (well below PDF 1.7's 19,200 px / 14,400 pt cap).
const MAX_CONTINUOUS_PAGE_HEIGHT_PX: f32 = 18_000.0;
/// Maximum display height of inline images (matches desktop preview `MAX_INLINE_IMAGE_HEIGHT`).
const MAX_INLINE_IMAGE_HEIGHT_PX: f32 = 560.0;
/// Footer reservation height when page numbers are enabled.
const PAGE_FOOTER_HEIGHT_PX: f32 = 28.0;
/// Corner radius helper values matching [`crate::theme::radius`].
const RADIUS_XS: f32 = 6.0;
const RADIUS_SM: f32 = 8.0;
const RADIUS_MD: f32 = 10.0;
const RADIUS_LG: f32 = 12.0;

/// Supported PDF page size presets (96-DPI logical pixels; `weftleaf-pdf` converts `1 px = 0.75 pt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfPageSize {
    /// ISO A4 (`210 × 297 mm` = `793.70 × 1122.52 px`).
    #[default]
    A4,
    /// US Letter (`8.5 × 11 in` = `816.0 × 1056.0 px`).
    Letter,
    /// ISO A5 (`148 × 210 mm` = `559.37 × 793.70 px`).
    A5,
    /// ISO A3 (`297 × 420 mm` = `1122.52 × 1587.40 px`).
    A3,
    /// Single continuous tall page matching preview reading width (auto-splits cleanly above 18,000 px).
    Continuous,
}

impl PdfPageSize {
    pub const ALL: &'static [Self] =
        &[Self::A4, Self::Letter, Self::A5, Self::A3, Self::Continuous];

    pub const fn label(self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
            Self::A5 => "A5",
            Self::A3 => "A3",
            Self::Continuous => "连续长页",
        }
    }

    /// Portrait `(width_px, height_px)` at 96 DPI for fixed paper presets.
    pub const fn portrait_size_px(self) -> Option<(f32, f32)> {
        match self {
            Self::A4 => Some((793.70, 1122.52)),
            Self::Letter => Some((816.0, 1056.0)),
            Self::A5 => Some((559.37, 793.70)),
            Self::A3 => Some((1122.52, 1587.40)),
            Self::Continuous => None,
        }
    }
}

/// Page orientation for fixed paper sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfOrientation {
    #[default]
    Portrait,
    Landscape,
}

impl PdfOrientation {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Portrait => "纵向",
            Self::Landscape => "横向",
        }
    }
}

/// Page margin presets (in 96-DPI logical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfMargins {
    None,
    Narrow,
    #[default]
    Normal,
    Wide,
}

impl PdfMargins {
    pub const ALL: &'static [Self] = &[Self::Normal, Self::Narrow, Self::Wide, Self::None];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "标准",
            Self::Narrow => "窄边距",
            Self::Wide => "宽边距",
            Self::None => "无边距",
        }
    }

    /// `(horizontal_px, top_px, bottom_px)` in logical 96-DPI pixels.
    pub const fn insets_px(self, continuous: bool) -> (f32, f32, f32) {
        if continuous {
            return match self {
                Self::None => (16.0, 16.0, 24.0),
                Self::Narrow => (28.0, 22.0, 36.0),
                Self::Normal => (40.0, 28.0, 52.0),
                Self::Wide => (64.0, 40.0, 64.0),
            };
        }
        match self {
            Self::None => (16.0, 16.0, 16.0),
            Self::Narrow => (36.0, 36.0, 38.0),
            Self::Normal => (56.0, 52.0, 54.0),
            Self::Wide => (82.0, 72.0, 72.0),
        }
    }
}

/// Pre-decoded image or fallback notice supplied by the host application for PDF embedding.
#[derive(Debug, Clone)]
pub enum PdfImageAsset {
    /// Native JPEG bytes passed directly to PDF `/DCTDecode` (EXIF orientation applied by `weftleaf-pdf`).
    Jpeg {
        bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    /// Straight-alpha RGBA8 pixels (top-down tightly packed; soft mask emitted automatically if needed).
    Rgba {
        pixels: Vec<u8>,
        width: u32,
        height: u32,
    },
    /// Honest fallback status card when an image is unavailable or blocked by privacy settings.
    Notice { title: String, subtitle: String },
}

/// Configuration controlling how a [`MarkdownDocument`] is laid out and exported to PDF.
#[derive(Debug, Clone)]
pub struct PdfExportOptions {
    pub page_size: PdfPageSize,
    pub orientation: PdfOrientation,
    pub margins: PdfMargins,
    /// Visual scale factor applied to typography & blocks (`0.75..=1.25`, default `1.0`).
    pub scale: f32,
    /// Optional top-of-document inline filename title (matching desktop preview).
    pub document_title: Option<String>,
    /// Whether to render the YAML frontmatter 「笔记属性」 panel when present.
    pub show_frontmatter: bool,
    /// Whether to print subtle centered page numbers (`第 X / N 页`) on fixed pages.
    pub show_page_numbers: bool,
    /// Whether to populate PDF `/Outlines` bookmark tree from Markdown H1–H6 headings.
    pub include_outlines: bool,
    /// Default Mermaid display mode (diagram vs source).
    pub mermaid_mode: MermaidDisplayMode,
    /// Optional per-Mermaid-block overrides (0-based Mermaid block index in document order).
    pub mermaid_block_modes: HashMap<usize, MermaidDisplayMode>,
    /// PDF document metadata (Title, Author, Subject, Creator).
    pub metadata: DocumentMetadata,
    /// Resolved image assets keyed by raw Markdown target string (local path or URL).
    pub images: HashMap<String, PdfImageAsset>,
}

impl Default for PdfExportOptions {
    fn default() -> Self {
        Self {
            page_size: PdfPageSize::A4,
            orientation: PdfOrientation::Portrait,
            margins: PdfMargins::Normal,
            scale: 1.0,
            document_title: None,
            show_frontmatter: true,
            show_page_numbers: true,
            include_outlines: true,
            mermaid_mode: MermaidDisplayMode::Diagram,
            mermaid_block_modes: HashMap::new(),
            metadata: DocumentMetadata {
                creator: "Weftleaf".to_string(),
                ..Default::default()
            },
            images: HashMap::new(),
        }
    }
}

/// Summary statistics returned after a successful PDF export.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PdfExportSummary {
    pub page_count: usize,
    pub outline_count: usize,
    pub link_count: usize,
    pub image_count: usize,
}

/// Renders `doc` to a complete PDF 1.7 document written into `out`.
pub fn export_markdown_to_pdf(
    doc: &MarkdownDocument,
    theme: &MarkdownTheme,
    options: &PdfExportOptions,
    font_book: &FontBook,
    out: impl Write,
) -> PdfResult<PdfExportSummary> {
    let shaper = PdfTextShaper::new(font_book);
    let mut engine = PdfLayoutEngine::new(theme, options, &shaper)?;
    engine.layout_document(doc)?;
    shaper.take_error()?;
    engine.write_pdf(font_book, out)
}

/// Convenience helper returning the exported PDF bytes directly in memory.
pub fn export_markdown_to_pdf_bytes(
    doc: &MarkdownDocument,
    theme: &MarkdownTheme,
    options: &PdfExportOptions,
    font_book: &FontBook,
) -> PdfResult<(Vec<u8>, PdfExportSummary)> {
    let mut buf = Vec::with_capacity(64 * 1024);
    let summary = export_markdown_to_pdf(doc, theme, options, font_book, &mut buf)?;
    Ok((buf, summary))
}

// ============================================================================
// Color & Font Shaping Bridge (`weftleaf-markdown` <-> `weftleaf-pdf`)
// ============================================================================

#[inline]
fn hsla_to_pdf(c: Hsla) -> Color {
    Color::hsla(
        c.h.clamp(0.0, 1.0),
        c.s.clamp(0.0, 1.0),
        c.l.clamp(0.0, 1.0),
        c.a.clamp(0.0, 1.0),
    )
}

#[inline]
fn font_weight_u16(w: FontWeight) -> u16 {
    (w.0.round() as i32).clamp(100, 900) as u16
}

struct PdfTextShaper<'a> {
    font_book: &'a FontBook,
    first_error: Mutex<Option<String>>,
}

impl<'a> PdfTextShaper<'a> {
    fn new(font_book: &'a FontBook) -> Self {
        Self {
            font_book,
            first_error: Mutex::new(None),
        }
    }

    fn record_error(&self, err: PdfError) {
        if let Ok(mut guard) = self.first_error.lock()
            && guard.is_none()
        {
            *guard = Some(err.to_string());
        }
    }

    fn take_error(&self) -> PdfResult<()> {
        if let Ok(mut guard) = self.first_error.lock()
            && let Some(msg) = guard.take()
        {
            return Err(PdfError::Invalid(msg));
        }
        Ok(())
    }

    fn empty_line(&self, size_px: f32) -> PdfShapedLine {
        self.font_book
            .shape_one(
                TextSpan {
                    text: "",
                    family: "Microsoft YaHei UI",
                    fallbacks: &["Segoe UI", "Arial"],
                    weight: 400,
                    italic: false,
                    color: Color::rgb(0.0, 0.0, 0.0),
                    background: None,
                    underline: false,
                    strikethrough: false,
                },
                size_px.max(1.0),
            )
            .unwrap_or_else(|_| {
                self.font_book
                    .shape(&[], size_px.max(1.0))
                    .expect("empty shape succeeds")
            })
    }
}

impl TextShaper for PdfTextShaper<'_> {
    type Line = PdfShapedLine;

    fn shape_runs(&self, runs: &[TextRunSpec], font_size_px: f32) -> Self::Line {
        let size_px = font_size_px.max(1.0);
        if runs.is_empty() || runs.iter().all(|r| r.text.is_empty()) {
            return self.empty_line(size_px);
        }

        // Build borrowed fallback slices alongside owned Vecs so `TextSpan` lifetimes stay valid.
        let fallback_vecs: Vec<Vec<&str>> = runs
            .iter()
            .map(|r| {
                let mut fb: Vec<&str> = r.font.fallbacks.iter().map(String::as_str).collect();
                for default_fb in [
                    "Microsoft YaHei UI",
                    "Segoe UI",
                    "Cambria Math",
                    "Segoe UI Symbol",
                ] {
                    if !fb
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(default_fb))
                        && !r.font.family.as_ref().eq_ignore_ascii_case(default_fb)
                    {
                        fb.push(default_fb);
                    }
                }
                fb
            })
            .collect();

        let spans: Vec<TextSpan<'_>> = runs
            .iter()
            .zip(fallback_vecs.iter())
            .filter(|(r, _)| !r.text.is_empty())
            .map(|(r, fb)| TextSpan {
                text: r.text.as_str(),
                family: r.font.family.as_ref(),
                fallbacks: fb.as_slice(),
                weight: font_weight_u16(r.font.weight),
                italic: r.font.italic,
                color: hsla_to_pdf(r.color),
                background: r.background.map(hsla_to_pdf),
                underline: r.underline.is_some(),
                strikethrough: r.strikethrough.is_some(),
            })
            .collect();

        match self.font_book.shape(&spans, size_px) {
            Ok(line) => line,
            Err(err) => {
                self.record_error(err);
                self.empty_line(size_px)
            }
        }
    }

    fn metrics(&self, line: &Self::Line) -> LineMetrics {
        let m = line.metrics();
        LineMetrics {
            width: m.width,
            ascent: m.ascent,
            descent: m.descent,
        }
    }
}

// ============================================================================
// Deferred Page Display List (Enables Multi-Page Callouts/Code/Tables & Continuous Mode)
// ============================================================================

#[derive(Clone)]
enum DrawOp {
    FillRect {
        rect: Rect,
        color: Color,
    },
    StrokeRect {
        rect: Rect,
        color: Color,
        width: f32,
    },
    FillRoundedRect {
        rect: Rect,
        radii: CornerRadii,
        color: Color,
    },
    StrokeRoundedRect {
        rect: Rect,
        radii: CornerRadii,
        color: Color,
        width: f32,
    },
    BorderLeft {
        rect: Rect,
        color: Color,
        width: f32,
    },
    BorderBottom {
        rect: Rect,
        color: Color,
        width: f32,
    },
    Line {
        a: Point,
        b: Point,
        color: Color,
        style: StrokeStyle,
    },
    FillPath {
        cmds: Vec<PdfPathCmd>,
        color: Color,
    },
    StrokePath {
        cmds: Vec<PdfPathCmd>,
        color: Color,
        style: StrokeStyle,
    },
    Text {
        baseline: Point,
        line: PdfShapedLine,
    },
    SvgIcon {
        svg: &'static [u8],
        rect: Rect,
        color: Color,
    },
    Image {
        image_idx: usize,
        rect: Rect,
        radius: f32,
    },
    ScaledGroup {
        tx: f32,
        ty: f32,
        scale_x: f32,
        scale_y: f32,
        clip: Option<Rect>,
        ops: Vec<DrawOp>,
    },
}

fn replay_ops(canvas: &mut Canvas, ops: &[DrawOp], images: &[ImageId]) -> PdfResult<()> {
    for op in ops {
        match op {
            DrawOp::FillRect { rect, color } => canvas.fill_rect(*rect, *color)?,
            DrawOp::StrokeRect { rect, color, width } => {
                canvas.stroke_rect(*rect, *color, *width)?
            }
            DrawOp::FillRoundedRect { rect, radii, color } => {
                canvas.fill_rounded_rect(*rect, *radii, *color)?;
            }
            DrawOp::StrokeRoundedRect {
                rect,
                radii,
                color,
                width,
            } => {
                canvas.stroke_rounded_rect(*rect, *radii, *color, *width)?;
            }
            DrawOp::BorderLeft { rect, color, width } => {
                canvas.border_left(*rect, *color, *width)?
            }
            DrawOp::BorderBottom { rect, color, width } => {
                canvas.border_bottom(*rect, *color, *width)?
            }
            DrawOp::Line { a, b, color, style } => canvas.line(*a, *b, *color, style)?,
            DrawOp::FillPath { cmds, color } => canvas.fill_path(cmds, *color)?,
            DrawOp::StrokePath { cmds, color, style } => {
                canvas.stroke_path(cmds, *color, style)?;
            }
            DrawOp::Text { baseline, line } => canvas.text(*baseline, line)?,
            DrawOp::SvgIcon { svg, rect, color } => canvas.svg_icon(svg, *rect, *color)?,
            DrawOp::Image {
                image_idx,
                rect,
                radius,
            } => {
                if let Some(&id) = images.get(*image_idx) {
                    canvas.image(id, *rect, *radius)?;
                }
            }
            DrawOp::ScaledGroup {
                tx,
                ty,
                scale_x,
                scale_y,
                clip,
                ops: inner,
            } => {
                if let Some(clip_rect) = clip {
                    canvas.with_clip(*clip_rect, |c| {
                        c.with_transform(*tx, *ty, *scale_x, *scale_y, |c2| {
                            replay_ops(c2, inner, images)
                        })
                    })?;
                } else {
                    canvas.with_transform(*tx, *ty, *scale_x, *scale_y, |c2| {
                        replay_ops(c2, inner, images)
                    })?;
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
enum DeferredLinkTarget {
    Uri(String),
    Anchor(String),
}

struct DeferredLink {
    page_idx: usize,
    rect: Rect,
    target: DeferredLinkTarget,
}

struct DeferredOutline {
    title: String,
    level: u8,
    page_idx: usize,
    y_px: f32,
}

#[derive(Clone)]
enum ContainerChrome {
    Callout {
        bg: Color,
        border: Color,
        radius: f32,
    },
    BlockQuote {
        bg: Color,
        bar: Color,
        radius: f32,
    },
}

struct ActiveContainer {
    x: f32,
    width: f32,
    pad_bottom: f32,
    chrome: ContainerChrome,
    /// Top Y coordinate on the *current* page where this container's slice began.
    page_start_y: f32,
    /// True if this container already started on an earlier page.
    continued_from_prev: bool,
    depth: usize,
}

#[derive(Default)]
struct PageBuffer {
    /// Underlay slices sorted by nesting depth (shallowest first so nested callouts sit on top).
    underlays: Vec<(usize, Vec<DrawOp>)>,
    content: Vec<DrawOp>,
    /// Whether any actual foreground content has been placed on this page yet.
    has_content: bool,
    /// Final height for continuous pages (ignored for fixed paper).
    used_bottom_y: f32,
}

enum RegisteredImage {
    Jpeg {
        bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    Rgba {
        pixels: Vec<u8>,
        width: u32,
        height: u32,
    },
}

// ============================================================================
// Core Layout & Pagination Engine
// ============================================================================

struct PdfLayoutEngine<'a> {
    theme: MarkdownTheme,
    options: &'a PdfExportOptions,
    shaper: &'a PdfTextShaper<'a>,

    continuous: bool,
    page_width: f32,
    page_height: f32,
    margin_top: f32,
    margin_bottom: f32,
    content_x: f32,
    content_width: f32,
    usable_bottom_y: f32,

    pages: Vec<PageBuffer>,
    current_page: usize,
    cursor_y: f32,
    containers: Vec<ActiveContainer>,

    links: Vec<DeferredLink>,
    outlines: Vec<DeferredOutline>,
    anchors: HashMap<String, (usize, f32)>,
    registered_images: Vec<RegisteredImage>,
    /// Deduplicates repeated references to the same image target into one PDF XObject.
    image_registry: HashMap<String, (usize, u32, u32)>,
    mermaid_index: usize,
}

impl<'a> PdfLayoutEngine<'a> {
    fn new(
        base_theme: &MarkdownTheme,
        options: &'a PdfExportOptions,
        shaper: &'a PdfTextShaper<'a>,
    ) -> PdfResult<Self> {
        let scale = options.scale.clamp(0.65, 1.5);
        let mut theme = base_theme.clone();
        theme.base_font_size = (base_theme.base_font_size * scale).clamp(9.0, 32.0);
        theme.math.display_font_size =
            (base_theme.math.display_font_size * scale).clamp(10.0, 36.0);

        let continuous = options.page_size == PdfPageSize::Continuous;
        let (margin_x, margin_top, margin_bottom_raw) = options.margins.insets_px(continuous);
        let footer_h = if !continuous && options.show_page_numbers {
            PAGE_FOOTER_HEIGHT_PX
        } else {
            0.0
        };
        let margin_bottom = margin_bottom_raw + footer_h;

        let (page_width, page_height) = match options.page_size.portrait_size_px() {
            Some((pw, ph)) => match options.orientation {
                PdfOrientation::Portrait => (pw, ph),
                PdfOrientation::Landscape => (ph, pw),
            },
            None => {
                let target_w = (theme.max_reading_width * scale).clamp(420.0, 1280.0);
                (target_w + margin_x * 2.0, MAX_CONTINUOUS_PAGE_HEIGHT_PX)
            }
        };

        let avail_w = (page_width - margin_x * 2.0).max(200.0);
        let max_col = (theme.max_reading_width * scale).max(320.0);
        let content_width = avail_w.min(max_col);
        let content_x = (page_width - content_width) * 0.5;
        let usable_bottom_y = (page_height - margin_bottom).max(margin_top + 120.0);

        Ok(Self {
            theme,
            options,
            shaper,
            continuous,
            page_width,
            page_height,
            margin_top,
            margin_bottom,
            content_x,
            content_width,
            usable_bottom_y,
            pages: vec![PageBuffer::default()],
            current_page: 0,
            cursor_y: margin_top,
            containers: Vec::new(),
            links: Vec::new(),
            outlines: Vec::new(),
            anchors: HashMap::new(),
            registered_images: Vec::new(),
            image_registry: HashMap::new(),
            mermaid_index: 0,
        })
    }

    fn current_page_mut(&mut self) -> &mut PageBuffer {
        &mut self.pages[self.current_page]
    }

    fn push_op(&mut self, op: DrawOp) {
        let page = self.current_page_mut();
        page.has_content = true;
        page.content.push(op);
    }

    fn remaining_height(&self) -> f32 {
        let container_bottom_pad: f32 = self.containers.iter().map(|c| c.pad_bottom).sum();
        (self.usable_bottom_y - container_bottom_pad - self.cursor_y).max(0.0)
    }

    fn fresh_page_body_height(&self) -> f32 {
        let container_top_pad = self.containers.len() as f32 * 8.0;
        let container_bottom_pad: f32 = self.containers.iter().map(|c| c.pad_bottom).sum();
        (self.usable_bottom_y - container_bottom_pad - self.margin_top - container_top_pad)
            .max(40.0)
    }

    fn is_near_top_of_page(&self) -> bool {
        !self.pages[self.current_page].has_content
    }

    fn emit_container_slice(
        page: &mut PageBuffer,
        c: &ActiveContainer,
        top_y: f32,
        bottom_y: f32,
        round_top: bool,
        round_bottom: bool,
    ) {
        let h = (bottom_y - top_y).max(1.0);
        let rect = Rect {
            x: c.x,
            y: top_y,
            width: c.width,
            height: h,
        };
        let mut ops = Vec::new();
        match c.chrome {
            ContainerChrome::Callout { bg, border, radius } => {
                let radii = CornerRadii {
                    tl: if round_top { radius } else { 0.0 },
                    tr: if round_top { radius } else { 0.0 },
                    br: if round_bottom { radius } else { 0.0 },
                    bl: if round_bottom { radius } else { 0.0 },
                };
                ops.push(DrawOp::FillRoundedRect {
                    rect,
                    radii,
                    color: bg,
                });
                ops.push(DrawOp::StrokeRoundedRect {
                    rect,
                    radii,
                    color: border,
                    width: 1.0,
                });
            }
            ContainerChrome::BlockQuote { bg, bar, radius } => {
                let radii = CornerRadii {
                    tl: 0.0,
                    tr: if round_top { radius } else { 0.0 },
                    br: if round_bottom { radius } else { 0.0 },
                    bl: 0.0,
                };
                ops.push(DrawOp::FillRoundedRect {
                    rect,
                    radii,
                    color: bg,
                });
                ops.push(DrawOp::BorderLeft {
                    rect,
                    color: bar,
                    width: 4.0,
                });
            }
        }
        page.underlays.push((c.depth, ops));
    }

    fn advance_page(&mut self) {
        let close_bottom = self.cursor_y;
        // Close open container chrome on the leaving page (flat bottom edge since it continues).
        let active_len = self.containers.len();
        for i in 0..active_len {
            let extra_pad: f32 = self.containers[i + 1..].iter().map(|c| c.pad_bottom).sum();
            let slice_bottom = (close_bottom + extra_pad + 6.0).min(self.usable_bottom_y);
            let round_top = !self.containers[i].continued_from_prev;
            let top_y = self.containers[i].page_start_y;
            let c_snapshot = ActiveContainer {
                x: self.containers[i].x,
                width: self.containers[i].width,
                pad_bottom: self.containers[i].pad_bottom,
                chrome: self.containers[i].chrome.clone(),
                page_start_y: top_y,
                continued_from_prev: self.containers[i].continued_from_prev,
                depth: self.containers[i].depth,
            };
            Self::emit_container_slice(
                &mut self.pages[self.current_page],
                &c_snapshot,
                top_y,
                slice_bottom,
                round_top,
                false,
            );
        }

        self.pages[self.current_page].used_bottom_y = self.pages[self.current_page]
            .used_bottom_y
            .max(close_bottom);

        self.pages.push(PageBuffer::default());
        self.current_page = self.pages.len() - 1;
        self.cursor_y = self.margin_top;

        // Re-open container slices at the top of the new page with subtle continuation padding.
        for c in &mut self.containers {
            c.page_start_y = self.cursor_y;
            c.continued_from_prev = true;
            self.cursor_y += 8.0;
        }
    }

    /// Ensures at least `needed_h` vertical space remains on the current page (breaking to a new
    /// page if needed and if we are not already at the top of a fresh page).
    fn ensure_space(&mut self, needed_h: f32) {
        if needed_h <= 0.0 {
            return;
        }
        if self.remaining_height() < needed_h && !self.is_near_top_of_page() {
            self.advance_page();
        }
    }

    fn push_container(
        &mut self,
        x: f32,
        width: f32,
        pad_top: f32,
        pad_bottom: f32,
        chrome: ContainerChrome,
    ) {
        let depth = self.containers.len();
        let start_y = self.cursor_y;
        self.containers.push(ActiveContainer {
            x,
            width,
            pad_bottom,
            chrome,
            page_start_y: start_y,
            continued_from_prev: false,
            depth,
        });
        self.cursor_y += pad_top;
    }

    fn pop_container(&mut self) {
        let Some(c) = self.containers.pop() else {
            return;
        };
        self.cursor_y += c.pad_bottom;
        let bottom_y = self.cursor_y;
        let round_top = !c.continued_from_prev;
        Self::emit_container_slice(
            &mut self.pages[self.current_page],
            &c,
            c.page_start_y,
            bottom_y,
            round_top,
            true,
        );
    }

    fn register_anchor(&mut self, heading_text: &str, page_idx: usize, y_px: f32) {
        let trimmed = heading_text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.anchors
            .entry(trimmed.to_lowercase())
            .or_insert((page_idx, y_px));
        let slug = slugify_heading(trimmed);
        if !slug.is_empty() {
            self.anchors.entry(slug).or_insert((page_idx, y_px));
        }
    }

    // ------------------------------------------------------------------------
    // Document Entry Point
    // ------------------------------------------------------------------------

    fn layout_document(&mut self, doc: &MarkdownDocument) -> PdfResult<()> {
        // 1. Optional top note title (matching preview's Obsidian inline title above "笔记属性")
        if let Some(title) = &self.options.document_title
            && !title.trim().is_empty()
        {
            self.layout_document_title(title);
        }

        // 2. Frontmatter 「笔记属性」 panel
        if self.options.show_frontmatter
            && let Some(fm) = &doc.frontmatter
            && !fm.properties.is_empty()
        {
            self.layout_frontmatter(fm);
        }

        // 3. Main blocks
        let x = self.content_x;
        let w = self.content_width;
        for block in &doc.blocks {
            self.layout_block(block, x, w, 0, None);
            self.cursor_y += 2.0;
        }

        // 4. Optional Footnotes footer
        if !doc.footnotes.is_empty() {
            self.layout_footnotes(&doc.footnotes, x, w);
        }

        // Record final content height for Continuous mode
        self.pages[self.current_page].used_bottom_y = self.pages[self.current_page]
            .used_bottom_y
            .max(self.cursor_y);

        Ok(())
    }

    fn layout_document_title(&mut self, title: &str) {
        let fs = self.theme.base_font_size * 1.72;
        let inlines = [Inline::Text(title.to_string())];
        let flow = compute_inline_flow_with(
            &inlines,
            &self.theme,
            fs,
            1.28,
            self.theme.text_heading,
            FontWeight::BOLD,
            self.content_width,
            false,
            self.shaper,
        );
        self.emit_inline_flow(
            &flow,
            self.content_x,
            self.content_width,
            FlowAlign::Left,
            true,
        );
        self.cursor_y += 10.0;
    }

    fn layout_frontmatter(&mut self, fm: &Frontmatter) {
        let x = self.content_x;
        let w = self.content_width;

        let visible_props: Vec<_> = fm
            .properties
            .iter()
            .filter(|prop| {
                let key_lower = prop.key.to_ascii_lowercase();
                !(key_lower == "title"
                    && self.options.document_title.as_deref() == fm.title.as_deref())
            })
            .collect();
        if visible_props.is_empty() {
            return;
        }

        self.ensure_space(48.0);

        // Panel heading: "笔记属性"
        let header_line = self.shaper.shape_single(
            "笔记属性",
            body_font_spec(&self.theme, FontWeight::MEDIUM, false),
            13.0,
            self.theme.property_label,
        );
        let hm = self.shaper.metrics(&header_line);
        let hh = (hm.ascent + hm.descent).max(17.0);
        self.push_op(DrawOp::Text {
            baseline: Point {
                x,
                y: self.cursor_y + hm.ascent,
            },
            line: header_line,
        });
        self.cursor_y += hh + 8.0;

        let label_col_w = 128.0_f32.min(w * 0.35);
        let val_x = x + label_col_w + 12.0;
        let val_w = (w - label_col_w - 12.0).max(80.0);

        for prop in visible_props {
            let key_lower = prop.key.to_ascii_lowercase();
            let icon = match key_lower.as_str() {
                "aliases" | "alias" => MdIcon::Aliases,
                "tags" | "tag" => MdIcon::Tag,
                _ => match &prop.value {
                    FrontmatterValue::List(_) => MdIcon::PropertyList,
                    _ => MdIcon::PropertyText,
                },
            };

            self.ensure_space(26.0);
            let row_top = self.cursor_y + 2.0;

            // Left icon + key
            self.push_op(DrawOp::SvgIcon {
                svg: icon.svg_bytes(),
                rect: Rect {
                    x,
                    y: row_top + 2.0,
                    width: 16.5,
                    height: 16.5,
                },
                color: hsla_to_pdf(self.theme.property_icon),
            });
            let max_key_w = (label_col_w - 28.0).max(24.0);
            let key_line = truncate_line_to_width(
                &prop.key,
                body_font_spec(&self.theme, FontWeight::NORMAL, false),
                13.5,
                self.theme.property_label,
                max_key_w,
                self.shaper,
            );
            let km = self.shaper.metrics(&key_line);
            self.push_op(DrawOp::Text {
                baseline: Point {
                    x: x + 24.5,
                    y: row_top + 2.0 + km.ascent,
                },
                line: key_line,
            });
            let left_h = (km.ascent + km.descent + 4.0).max(22.0);

            // Right values (wrapping pills / paginating text)
            let start_page = self.current_page;
            match &prop.value {
                FrontmatterValue::List(items) if matches!(key_lower.as_str(), "tags" | "tag") => {
                    let right_h = self.emit_frontmatter_pills(items, val_x, row_top, val_w, true);
                    self.cursor_y = row_top + left_h.max(right_h) + 5.0;
                }
                FrontmatterValue::List(items) => {
                    let right_h = self.emit_frontmatter_pills(items, val_x, row_top, val_w, false);
                    self.cursor_y = row_top + left_h.max(right_h) + 5.0;
                }
                FrontmatterValue::Scalar(s) | FrontmatterValue::Nested(s) => {
                    let inlines = [Inline::Text(s.clone())];
                    let flow = compute_inline_flow_with(
                        &inlines,
                        &self.theme,
                        13.5,
                        1.45,
                        self.theme.alias_chip_text,
                        FontWeight::NORMAL,
                        val_w,
                        false,
                        self.shaper,
                    );
                    self.cursor_y = row_top;
                    self.emit_inline_flow(&flow, val_x, val_w, FlowAlign::Left, true);
                    if self.current_page == start_page {
                        self.cursor_y = self.cursor_y.max(row_top + left_h) + 5.0;
                    } else {
                        self.cursor_y += 5.0;
                    }
                }
            }
        }

        // Bottom hairline divider
        self.cursor_y += 10.0;
        self.push_op(DrawOp::Line {
            a: Point {
                x,
                y: self.cursor_y,
            },
            b: Point {
                x: x + w,
                y: self.cursor_y,
            },
            color: hsla_to_pdf(self.theme.border_subtle),
            style: StrokeStyle {
                width: 1.0,
                ..Default::default()
            },
        });
        self.cursor_y += 10.0;
    }

    fn emit_frontmatter_pills(
        &mut self,
        items: &[String],
        start_x: f32,
        start_y: f32,
        max_w: f32,
        is_tag: bool,
    ) -> f32 {
        let mut cur_x = start_x;
        let mut cur_y = start_y;
        let mut row_h = 0.0_f32;
        let gap_x = 8.0;
        let gap_y = 5.0;

        for item in items {
            let (fs, weight, color, pad_x, pad_y, bg, border, rad) = if is_tag {
                (
                    12.5,
                    FontWeight::MEDIUM,
                    self.theme.tag_text,
                    10.0,
                    2.5,
                    Some(hsla_to_pdf(self.theme.tag_bg)),
                    Some(hsla_to_pdf(self.theme.tag_border)),
                    999.0,
                )
            } else {
                (
                    13.5,
                    FontWeight::NORMAL,
                    self.theme.alias_chip_text,
                    6.0,
                    2.0,
                    (self.theme.alias_chip_bg.a > 0.01)
                        .then(|| hsla_to_pdf(self.theme.alias_chip_bg)),
                    None,
                    RADIUS_SM,
                )
            };

            let line = self.shaper.shape_single(
                item,
                body_font_spec(&self.theme, weight, false),
                fs,
                color,
            );
            let m = self.shaper.metrics(&line);
            let pill_w = m.width + pad_x * 2.0;
            let pill_h = m.ascent + m.descent + pad_y * 2.0;

            if cur_x > start_x && (cur_x - start_x) + pill_w > max_w {
                cur_x = start_x;
                cur_y += row_h + gap_y;
                row_h = 0.0;
            }

            let rect = Rect {
                x: cur_x,
                y: cur_y,
                width: pill_w,
                height: pill_h,
            };
            let clamped_r = rad.min(pill_h * 0.5).min(pill_w * 0.5);
            if let Some(bg_col) = bg {
                self.push_op(DrawOp::FillRoundedRect {
                    rect,
                    radii: CornerRadii::all(clamped_r),
                    color: bg_col,
                });
            }
            if let Some(border_col) = border {
                self.push_op(DrawOp::StrokeRoundedRect {
                    rect,
                    radii: CornerRadii::all(clamped_r),
                    color: border_col,
                    width: 1.0,
                });
            }
            self.push_op(DrawOp::Text {
                baseline: Point {
                    x: cur_x + pad_x,
                    y: cur_y + pad_y + m.ascent,
                },
                line,
            });

            cur_x += pill_w + gap_x;
            row_h = row_h.max(pill_h);
        }

        (cur_y + row_h - start_y).max(20.0)
    }

    // ------------------------------------------------------------------------
    // Block Layout Dispatcher
    // ------------------------------------------------------------------------

    fn layout_block(
        &mut self,
        block: &Block,
        x: f32,
        w: f32,
        list_depth: usize,
        text_tint: Option<Hsla>,
    ) {
        match block {
            Block::Heading {
                level,
                inlines,
                plain_text,
                ..
            } => {
                self.layout_heading(*level, inlines, plain_text, x, w);
            }
            Block::Paragraph { inlines, .. } => {
                self.layout_paragraph(inlines, x, w, text_tint);
            }
            Block::DisplayMath { latex, .. } => {
                self.layout_display_math(latex, x, w);
            }
            Block::Mermaid { code, .. } => {
                let idx = self.mermaid_index;
                self.mermaid_index += 1;
                self.layout_mermaid_block(idx, code, x, w);
            }
            Block::CodeBlock {
                language,
                code,
                indented,
                notice,
                ..
            } => {
                if *indented {
                    self.layout_indented_code_block(code, x, w);
                } else {
                    self.layout_fenced_code_block(
                        language.as_deref(),
                        code,
                        notice.as_deref(),
                        x,
                        w,
                    );
                }
            }
            Block::Callout {
                kind,
                title,
                blocks,
                ..
            } => {
                self.layout_callout(*kind, title, blocks, x, w, list_depth);
            }
            Block::BlockQuote { blocks, .. } => {
                self.layout_blockquote(blocks, x, w, list_depth);
            }
            Block::List {
                ordered_start,
                items,
                ..
            } => {
                self.layout_list(*ordered_start, items, x, w, list_depth);
            }
            Block::Table {
                alignments,
                headers,
                rows,
                ..
            } => {
                self.layout_table(alignments, headers, rows, x, w);
            }
            Block::ThematicBreak { .. } => {
                self.ensure_space(24.0);
                self.cursor_y += 14.0;
                self.push_op(DrawOp::Line {
                    a: Point {
                        x,
                        y: self.cursor_y,
                    },
                    b: Point {
                        x: x + w,
                        y: self.cursor_y,
                    },
                    color: hsla_to_pdf(self.theme.border),
                    style: StrokeStyle {
                        width: 1.0,
                        ..Default::default()
                    },
                });
                self.cursor_y += 14.0;
            }
            Block::RawHtml { raw, .. } => {
                self.layout_raw_html(raw, x, w);
            }
        }
    }

    fn layout_heading(&mut self, level: u8, inlines: &[Inline], plain_text: &str, x: f32, w: f32) {
        let base = self.theme.base_font_size;
        let (font_px, mt_px, mb_px, weight) = match level {
            1 => (base * 1.56, 18.0, 8.0, FontWeight::BOLD),
            2 => (base * 1.28, 18.0, 6.0, FontWeight::BOLD),
            3 => (base * 1.12, 14.0, 5.0, FontWeight::SEMIBOLD),
            4 => (base * 1.03, 12.0, 4.0, FontWeight::SEMIBOLD),
            5 => (base * 0.96, 10.0, 4.0, FontWeight::SEMIBOLD),
            _ => (base * 0.90, 8.0, 4.0, FontWeight::MEDIUM),
        };
        let heading_color = if level <= 4 {
            self.theme.text_heading
        } else {
            self.theme.text_secondary
        };

        let flow = compute_inline_flow_with(
            inlines,
            &self.theme,
            font_px,
            1.38,
            heading_color,
            weight,
            w,
            false,
            self.shaper,
        );

        // Keep-with-next: avoid stranding a heading alone at the bottom of a page.
        let keep_h = mt_px + flow.total_height + mb_px + 44.0;
        if !self.is_near_top_of_page() {
            if self.remaining_height() < keep_h {
                self.advance_page();
            } else {
                self.cursor_y += mt_px;
            }
        }

        let heading_page = self.current_page;
        let heading_y = self.cursor_y;
        self.register_anchor(plain_text, heading_page, heading_y);
        if self.options.include_outlines && !plain_text.trim().is_empty() {
            self.outlines.push(DeferredOutline {
                title: plain_text.trim().to_string(),
                level: level.clamp(1, 6),
                page_idx: heading_page,
                y_px: heading_y,
            });
        }

        self.emit_inline_flow(&flow, x, w, FlowAlign::Left, true);
        self.cursor_y += mb_px;
    }

    fn layout_paragraph(&mut self, inlines: &[Inline], x: f32, w: f32, text_tint: Option<Hsla>) {
        let media_items = extract_media_inlines(inlines);
        let has_non_media = has_visible_non_media(inlines);
        let color = text_tint.unwrap_or(self.theme.text_primary);

        self.cursor_y += 4.0;

        if has_non_media {
            let flow = compute_inline_flow_with(
                inlines,
                &self.theme,
                self.theme.base_font_size,
                self.theme.line_height_ratio,
                color,
                FontWeight::NORMAL,
                w,
                false,
                self.shaper,
            );
            self.emit_inline_flow(&flow, x, w, FlowAlign::Left, true);
            if !media_items.is_empty() {
                self.cursor_y += 8.0;
            }
        }

        for (idx, (target, alt, is_remote, is_wiki_embed)) in media_items.into_iter().enumerate() {
            if idx > 0 {
                self.cursor_y += 8.0;
            }
            self.layout_media(&target, &alt, is_remote, is_wiki_embed, x, w);
        }

        self.cursor_y += 4.0;
    }

    fn layout_media(
        &mut self,
        target: &str,
        alt: &str,
        is_remote: bool,
        is_wiki_embed: bool,
        x: f32,
        w: f32,
    ) {
        if let Some(&(img_idx, disp_w, disp_h)) = self.image_registry.get(target) {
            self.emit_image_frame(img_idx, disp_w, disp_h, alt, target, x, w);
            return;
        }
        match self.options.images.get(target) {
            Some(PdfImageAsset::Jpeg {
                bytes,
                width,
                height,
            }) if *width > 0 && *height > 0 => {
                let (disp_w, disp_h) = jpeg_display_dimensions(bytes, *width, *height);
                let img_idx = self.registered_images.len();
                self.registered_images.push(RegisteredImage::Jpeg {
                    bytes: bytes.clone(),
                    width: *width,
                    height: *height,
                });
                self.image_registry
                    .insert(target.to_string(), (img_idx, disp_w, disp_h));
                self.emit_image_frame(img_idx, disp_w, disp_h, alt, target, x, w);
            }
            Some(PdfImageAsset::Rgba {
                pixels,
                width,
                height,
            }) if *width > 0 && *height > 0 => {
                let img_idx = self.registered_images.len();
                self.registered_images.push(RegisteredImage::Rgba {
                    pixels: pixels.clone(),
                    width: *width,
                    height: *height,
                });
                self.image_registry
                    .insert(target.to_string(), (img_idx, *width, *height));
                self.emit_image_frame(img_idx, *width, *height, alt, target, x, w);
            }
            Some(PdfImageAsset::Notice { title, subtitle }) => {
                self.emit_media_status_card(title, subtitle, x, w);
            }
            _ => {
                let title = if !alt.trim().is_empty() {
                    alt.trim().to_string()
                } else if is_wiki_embed {
                    format!("![[{target}]]")
                } else {
                    target.to_string()
                };
                let subtitle = if is_remote {
                    "远程图片未加载（可在设置中开启自动加载或在预览中加载后再导出）".to_string()
                } else {
                    format!("本地图片不可用：{target}")
                };
                self.emit_media_status_card(&title, &subtitle, x, w);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_frame(
        &mut self,
        image_idx: usize,
        img_w: u32,
        img_h: u32,
        alt: &str,
        target: &str,
        x: f32,
        avail_w: f32,
    ) {
        let ratio = (img_w as f32 / img_h as f32).max(0.05);
        let max_h =
            MAX_INLINE_IMAGE_HEIGHT_PX.min((self.fresh_page_body_height() - 48.0).max(80.0));
        let mut draw_w = (img_w as f32).min(avail_w).min(max_h * ratio).max(16.0);
        let mut draw_h = (draw_w / ratio).clamp(16.0, max_h);
        if draw_w > avail_w {
            draw_w = avail_w;
            draw_h = (draw_w / ratio).max(16.0);
        }

        let caption_text = (!alt.trim().is_empty() && alt.trim() != target).then(|| alt.trim());
        let caption_flow = caption_text.map(|cap| {
            let inlines = [Inline::Text(cap.to_string())];
            compute_inline_flow_with(
                &inlines,
                &self.theme,
                12.5,
                1.44,
                self.theme.text_muted,
                FontWeight::NORMAL,
                avail_w,
                false,
                self.shaper,
            )
        });
        let caption_h = caption_flow.as_ref().map_or(0.0, |f| 6.0 + f.total_height);

        self.ensure_space(draw_h + caption_h + 12.0);
        self.cursor_y += 6.0;

        let rect = Rect {
            x,
            y: self.cursor_y,
            width: draw_w,
            height: draw_h,
        };
        self.push_op(DrawOp::Image {
            image_idx,
            rect,
            radius: RADIUS_MD,
        });
        self.push_op(DrawOp::StrokeRoundedRect {
            rect,
            radii: CornerRadii::all(RADIUS_MD),
            color: hsla_to_pdf(self.theme.border.opacity(0.55)),
            width: 1.0,
        });
        self.cursor_y += draw_h;

        if let Some(flow) = caption_flow {
            self.cursor_y += 6.0;
            self.emit_inline_flow(&flow, x, avail_w, FlowAlign::Left, false);
        }
        self.cursor_y += 6.0;
    }

    fn emit_media_status_card(&mut self, title: &str, subtitle: &str, x: f32, w: f32) {
        let card_h = 46.0;
        self.ensure_space(card_h + 8.0);
        self.cursor_y += 4.0;
        let rect = Rect {
            x,
            y: self.cursor_y,
            width: w,
            height: card_h,
        };
        self.push_op(DrawOp::FillRoundedRect {
            rect,
            radii: CornerRadii::all(RADIUS_LG),
            color: hsla_to_pdf(self.theme.surface_subtle),
        });
        self.push_op(DrawOp::StrokeRoundedRect {
            rect,
            radii: CornerRadii::all(RADIUS_LG),
            color: hsla_to_pdf(self.theme.border),
            width: 1.0,
        });
        self.push_op(DrawOp::SvgIcon {
            svg: MdIcon::Image.svg_bytes(),
            rect: Rect {
                x: x + 12.0,
                y: self.cursor_y + (card_h - 18.5) * 0.5,
                width: 18.5,
                height: 18.5,
            },
            color: hsla_to_pdf(self.theme.text_muted),
        });
        let text_x = x + 38.0;
        let t_line = self.shaper.shape_single(
            title,
            body_font_spec(&self.theme, FontWeight::MEDIUM, false),
            12.5,
            self.theme.text_primary,
        );
        let tm = self.shaper.metrics(&t_line);
        self.push_op(DrawOp::Text {
            baseline: Point {
                x: text_x,
                y: self.cursor_y + 8.0 + tm.ascent,
            },
            line: t_line,
        });
        let s_line = self.shaper.shape_single(
            subtitle,
            body_font_spec(&self.theme, FontWeight::NORMAL, false),
            11.5,
            self.theme.text_muted,
        );
        let sm = self.shaper.metrics(&s_line);
        self.push_op(DrawOp::Text {
            baseline: Point {
                x: text_x,
                y: self.cursor_y + 25.0 + sm.ascent,
            },
            line: s_line,
        });
        self.cursor_y += card_h + 4.0;
    }

    // ------------------------------------------------------------------------
    // Display Math & Shared MathBox Drawing
    // ------------------------------------------------------------------------

    fn layout_display_math(&mut self, latex: &str, x: f32, w: f32) {
        let ast = parse_latex(latex);
        let mbox = layout_math_with(
            &ast,
            self.theme.math.display_font_size,
            MathStyle::Display,
            &self.theme.math,
            self.shaper,
        );
        let pad_x = 12.0;
        let pad_top = 8.0;
        let pad_bottom = 14.0;
        let inner_w = (w - pad_x * 2.0).max(40.0);
        let max_h = (self.fresh_page_body_height() - pad_top - pad_bottom - 20.0).max(60.0);
        let scale_w = if mbox.width > inner_w && mbox.width > 0.0 {
            inner_w / mbox.width
        } else {
            1.0
        };
        let scale_h = if mbox.total_height() > max_h && mbox.total_height() > 0.0 {
            max_h / mbox.total_height()
        } else {
            1.0
        };
        let fit_scale = scale_w.min(scale_h).clamp(0.10, 1.0);
        let rendered_w = mbox.width * fit_scale;
        let rendered_ascent = mbox.ascent * fit_scale;
        let rendered_h = mbox.total_height() * fit_scale;
        let block_h = pad_top + rendered_h + pad_bottom;

        self.ensure_space(block_h + 16.0);
        self.cursor_y += 8.0;

        let origin_x = x + pad_x + ((inner_w - rendered_w) * 0.5).max(0.0);
        let baseline_y = self.cursor_y + pad_top + rendered_ascent;

        if (fit_scale - 1.0).abs() < 0.001 {
            let mut ops = Vec::new();
            emit_math_box_ops(&mbox, origin_x, baseline_y, &mut ops);
            let page = self.current_page_mut();
            page.has_content = true;
            page.content.extend(ops);
        } else {
            let mut ops = Vec::new();
            emit_math_box_ops(&mbox, 0.0, 0.0, &mut ops);
            self.push_op(DrawOp::ScaledGroup {
                tx: origin_x,
                ty: baseline_y,
                scale_x: fit_scale,
                scale_y: fit_scale,
                clip: None,
                ops,
            });
        }

        self.cursor_y += block_h + 8.0;
    }

    // ------------------------------------------------------------------------
    // Mermaid Diagram & Shared MermaidCanvas Drawing
    // ------------------------------------------------------------------------

    fn layout_mermaid_block(&mut self, mermaid_idx: usize, code: &str, x: f32, w: f32) {
        let desired_mode = self
            .options
            .mermaid_block_modes
            .get(&mermaid_idx)
            .copied()
            .unwrap_or(self.options.mermaid_mode);
        let parsed = parse_mermaid(code);
        match (desired_mode, parsed) {
            (MermaidDisplayMode::Diagram, Ok(diag)) => {
                let mcanvas = layout_mermaid_with(&diag, &self.theme.mermaid, 1.0, self.shaper);
                if mcanvas.width <= 0.0 || mcanvas.height <= 0.0 {
                    return;
                }
                let pad_x = 8.0;
                let pad_top = 6.0;
                let pad_bottom = 14.0;
                let inner_w = (w - pad_x * 2.0).max(80.0);
                let max_h =
                    (self.fresh_page_body_height() - pad_top - pad_bottom - 20.0).max(120.0);

                let scale_w = (inner_w / mcanvas.width).min(1.0);
                let scale_h = (max_h / mcanvas.height).min(1.0);
                let fit_scale = scale_w.min(scale_h).clamp(0.10, 1.0);
                let draw_w = mcanvas.width * fit_scale;
                let draw_h = mcanvas.height * fit_scale;
                let block_h = pad_top + draw_h + pad_bottom;

                self.ensure_space(block_h + 16.0);
                self.cursor_y += 8.0;

                let ox = x + pad_x + ((inner_w - draw_w) * 0.5).max(0.0);
                let oy = self.cursor_y + pad_top;

                let mut ops = Vec::new();
                emit_mermaid_canvas_ops(&mcanvas, self.shaper, &mut ops);
                self.push_op(DrawOp::ScaledGroup {
                    tx: ox,
                    ty: oy,
                    scale_x: fit_scale,
                    scale_y: fit_scale,
                    clip: Some(Rect {
                        x: ox,
                        y: oy,
                        width: draw_w + 1.0,
                        height: draw_h + 1.0,
                    }),
                    ops,
                });

                self.cursor_y += block_h + 8.0;
            }
            (_, Err(err)) => {
                self.layout_fenced_code_block(
                    Some("mermaid"),
                    code,
                    Some(&format!("Mermaid 语法未能渲染为图表（已保留源码）：{err}")),
                    x,
                    w,
                );
            }
            (MermaidDisplayMode::Source, Ok(_)) => {
                self.layout_fenced_code_block(Some("mermaid"), code, None, x, w);
            }
        }
    }

    // ------------------------------------------------------------------------
    // Fenced & Indented Code Blocks (Syntax Highlighted + Wrapping + Multi-Page)
    // ------------------------------------------------------------------------

    fn layout_fenced_code_block(
        &mut self,
        language: Option<&str>,
        code: &str,
        notice: Option<&str>,
        x: f32,
        w: f32,
    ) {
        let t = self.theme.clone();
        let hl_lines = highlight_code(language, code);
        let line_count = hl_lines.len().max(1);
        let lang_label = Language::display_label(language);
        let show_gutter = t.show_code_line_numbers && line_count > 1;
        let gutter_digits = line_count.to_string().len().max(2);
        let gutter_w = if show_gutter {
            (gutter_digits as f32 * 8.2) + 14.0
        } else {
            0.0
        };

        let code_fs = (t.base_font_size - 2.0).max(11.5);
        let gutter_fs = (t.base_font_size - 3.0).max(10.5);
        let code_lh = code_fs * 1.58;
        let pad_x = 12.0;
        let code_avail_w = (w - pad_x * 2.0 - gutter_w).max(80.0);

        // Pre-shape every logical code line, soft-wrapping overlong lines so nothing clips!
        struct WrappedCodeRow {
            line_no: Option<usize>,
            shaped: PdfShapedLine,
        }
        let mut wrapped_rows: Vec<WrappedCodeRow> = Vec::with_capacity(hl_lines.len());
        let mono_font = mono_font_spec(&t);

        for (idx, hl_line) in hl_lines.iter().enumerate() {
            let runs = build_highlighted_runs(&hl_line.text, &hl_line.spans, &t.syntax, &mono_font);
            let full = self.shaper.shape_runs(&runs, code_fs);
            if self.shaper.metrics(&full).width <= code_avail_w + 1.0 || hl_line.text.is_empty() {
                wrapped_rows.push(WrappedCodeRow {
                    line_no: Some(idx + 1),
                    shaped: full,
                });
            } else {
                // Split into visual chunks that fit inside `code_avail_w`.
                let chunks = wrap_code_line_runs(&runs, code_fs, code_avail_w, self.shaper);
                for (ci, chunk_shaped) in chunks.into_iter().enumerate() {
                    wrapped_rows.push(WrappedCodeRow {
                        line_no: (ci == 0).then_some(idx + 1),
                        shaped: chunk_shaped,
                    });
                }
            }
        }

        let header_h = 33.0;
        let notice_flow = notice.map(|msg| {
            let inlines = [Inline::Text(msg.to_string())];
            compute_inline_flow_with(
                &inlines,
                &t,
                12.0,
                1.45,
                t.warn_text,
                FontWeight::NORMAL,
                (w - 24.0).max(60.0),
                false,
                self.shaper,
            )
        });
        let notice_h = notice_flow.as_ref().map_or(0.0, |f| f.total_height + 12.0);

        // Keep header + notice + at least 2 code rows together when starting a code block.
        let min_start_h = header_h + notice_h + 20.0 + (code_lh * wrapped_rows.len().min(2) as f32);
        self.ensure_space(min_start_h + 16.0);
        self.cursor_y += 8.0;

        let mut row_idx = 0usize;
        let mut is_first_slice = true;

        while row_idx < wrapped_rows.len() || is_first_slice {
            let slice_top = self.cursor_y;
            let top_chrome_h = if is_first_slice {
                header_h + notice_h
            } else {
                0.0
            };
            let pad_top = 10.0;
            let pad_bot = 10.0;
            let avail_for_rows =
                (self.remaining_height() - top_chrome_h - pad_top - pad_bot).max(0.0);
            let mut take_count = (avail_for_rows / (code_lh + 1.0)).floor() as usize;
            if take_count == 0 && !wrapped_rows.is_empty() {
                if !is_first_slice && !self.is_near_top_of_page() {
                    self.advance_page();
                    continue;
                }
                take_count = 1;
            }
            let end_idx = (row_idx + take_count).min(wrapped_rows.len());
            let is_last_slice = end_idx >= wrapped_rows.len();

            let rows_in_slice = end_idx - row_idx;
            let body_h = pad_top + (rows_in_slice as f32 * (code_lh + 1.0)).max(code_lh) + pad_bot;
            let slice_h = top_chrome_h + body_h;
            let slice_rect = Rect {
                x,
                y: slice_top,
                width: w,
                height: slice_h,
            };
            let radii = CornerRadii {
                tl: if is_first_slice { RADIUS_LG } else { 0.0 },
                tr: if is_first_slice { RADIUS_LG } else { 0.0 },
                br: if is_last_slice { RADIUS_LG } else { 0.0 },
                bl: if is_last_slice { RADIUS_LG } else { 0.0 },
            };

            // Card background
            self.push_op(DrawOp::FillRoundedRect {
                rect: slice_rect,
                radii,
                color: hsla_to_pdf(t.code_bg),
            });

            let mut cur_y = slice_top;
            if is_first_slice {
                // Header bar
                let header_rect = Rect {
                    x,
                    y: cur_y,
                    width: w,
                    height: header_h,
                };
                self.push_op(DrawOp::FillRoundedRect {
                    rect: header_rect,
                    radii: CornerRadii {
                        tl: RADIUS_LG,
                        tr: RADIUS_LG,
                        br: 0.0,
                        bl: 0.0,
                    },
                    color: hsla_to_pdf(t.code_header_bg),
                });
                self.push_op(DrawOp::BorderBottom {
                    rect: header_rect,
                    color: hsla_to_pdf(t.code_border),
                    width: 1.0,
                });

                // Code icon + language badge + line count
                self.push_op(DrawOp::SvgIcon {
                    svg: MdIcon::Code.svg_bytes(),
                    rect: Rect {
                        x: x + 12.0,
                        y: cur_y + (header_h - 16.0) * 0.5,
                        width: 16.0,
                        height: 16.0,
                    },
                    color: hsla_to_pdf(t.code_lang_badge_text),
                });

                let badge_line = self.shaper.shape_single(
                    &lang_label,
                    body_font_spec(&t, FontWeight::SEMIBOLD, false),
                    11.0,
                    t.code_lang_badge_text,
                );
                let bm = self.shaper.metrics(&badge_line);
                let badge_w = bm.width + 14.0;
                let badge_h = bm.ascent + bm.descent + 4.0;
                let badge_x = x + 36.0;
                let badge_y = cur_y + (header_h - badge_h) * 0.5;
                self.push_op(DrawOp::FillRoundedRect {
                    rect: Rect {
                        x: badge_x,
                        y: badge_y,
                        width: badge_w,
                        height: badge_h,
                    },
                    radii: CornerRadii::all(RADIUS_XS),
                    color: hsla_to_pdf(t.code_lang_badge_bg),
                });
                self.push_op(DrawOp::Text {
                    baseline: Point {
                        x: badge_x + 7.0,
                        y: badge_y + 2.0 + bm.ascent,
                    },
                    line: badge_line,
                });

                let count_text = format!("{line_count} 行");
                let count_line = self.shaper.shape_single(
                    &count_text,
                    body_font_spec(&t, FontWeight::NORMAL, false),
                    11.0,
                    t.text_muted,
                );
                let cm = self.shaper.metrics(&count_line);
                self.push_op(DrawOp::Text {
                    baseline: Point {
                        x: badge_x + badge_w + 8.0,
                        y: cur_y + (header_h - (cm.ascent + cm.descent)) * 0.5 + cm.ascent,
                    },
                    line: count_line,
                });

                cur_y += header_h;

                // Optional notice bar
                if let Some(ref flow) = notice_flow {
                    let n_rect = Rect {
                        x,
                        y: cur_y,
                        width: w,
                        height: notice_h,
                    };
                    self.push_op(DrawOp::FillRect {
                        rect: n_rect,
                        color: hsla_to_pdf(t.warn_bg),
                    });
                    self.push_op(DrawOp::BorderBottom {
                        rect: n_rect,
                        color: hsla_to_pdf(t.warn_border),
                        width: 1.0,
                    });
                    let saved = self.cursor_y;
                    self.cursor_y = cur_y + 6.0;
                    self.emit_inline_flow(
                        flow,
                        x + 12.0,
                        (w - 24.0).max(60.0),
                        FlowAlign::Left,
                        false,
                    );
                    self.cursor_y = saved;
                    cur_y += notice_h;
                }
            }

            // Code rows inside slice
            cur_y += pad_top;
            for row in &wrapped_rows[row_idx..end_idx] {
                let rm = self.shaper.metrics(&row.shaped);
                let text_ascent = rm.ascent.max(code_fs * 0.8);
                let row_baseline = cur_y + (code_lh - (rm.ascent + rm.descent)) * 0.5 + text_ascent;

                if show_gutter && let Some(ln) = row.line_no {
                    let ln_str = ln.to_string();
                    let ln_line = self.shaper.shape_single(
                        &ln_str,
                        mono_font.clone(),
                        gutter_fs,
                        t.code_gutter,
                    );
                    let lm = self.shaper.metrics(&ln_line);
                    let ln_x = (x + pad_x + gutter_w - 12.0 - lm.width).max(x + pad_x);
                    self.push_op(DrawOp::Text {
                        baseline: Point {
                            x: ln_x,
                            y: row_baseline,
                        },
                        line: ln_line,
                    });
                }

                self.push_op(DrawOp::Text {
                    baseline: Point {
                        x: x + pad_x + gutter_w,
                        y: row_baseline,
                    },
                    line: row.shaped.clone(),
                });
                cur_y += code_lh + 1.0;
            }

            // Outer border on top
            self.push_op(DrawOp::StrokeRoundedRect {
                rect: slice_rect,
                radii,
                color: hsla_to_pdf(t.code_border),
                width: 1.0,
            });

            self.cursor_y = slice_top + slice_h;
            row_idx = end_idx;
            is_first_slice = false;

            if !is_last_slice {
                self.advance_page();
            }
        }

        self.cursor_y += 8.0;
    }

    fn layout_indented_code_block(&mut self, code: &str, x: f32, w: f32) {
        let t = self.theme.clone();
        let fs = (t.base_font_size * 0.87).max(11.5);
        let lh = fs * 1.5;
        let trimmed = code.trim_end_matches(['\r', '\n']);
        let inner_x = x + 28.0;
        let inner_w = (w - 28.0).max(80.0);
        let mono_font = mono_font_spec(&t);

        self.cursor_y += 4.0;
        let lines: Vec<&str> = if trimmed.is_empty() {
            vec![""]
        } else {
            trimmed
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .collect()
        };

        let mut guide_start_y = self.cursor_y;
        for raw_line in lines {
            let row_h = lh + 4.0;
            if self.remaining_height() < row_h + 4.0 && !self.is_near_top_of_page() {
                if self.cursor_y > guide_start_y + 2.0 {
                    self.push_op(DrawOp::Line {
                        a: Point {
                            x: x + 10.0,
                            y: guide_start_y + 2.0,
                        },
                        b: Point {
                            x: x + 10.0,
                            y: self.cursor_y - 2.0,
                        },
                        color: hsla_to_pdf(t.border),
                        style: StrokeStyle {
                            width: 1.0,
                            ..Default::default()
                        },
                    });
                }
                self.advance_page();
                guide_start_y = self.cursor_y;
            }

            if raw_line.is_empty() {
                self.cursor_y += fs * 1.45 + 2.0;
                continue;
            }

            let display = if raw_line.contains('\t') {
                raw_line.replace('\t', "    ")
            } else {
                raw_line.to_string()
            };
            let run = TextRunSpec {
                text: display,
                font: mono_font.clone(),
                color: t.inline_code_text,
                background: None,
                underline: None,
                strikethrough: None,
            };
            let wrapped = wrap_code_line_runs(&[run], fs, (inner_w - 13.0).max(40.0), self.shaper);
            for chunk in wrapped {
                let cm = self.shaper.metrics(&chunk);
                let pill_h = cm.ascent + cm.descent + 4.0;
                let pill_w = (cm.width + 13.0).min(inner_w);
                if self.remaining_height() < pill_h + 2.0 && !self.is_near_top_of_page() {
                    if self.cursor_y > guide_start_y + 2.0 {
                        self.push_op(DrawOp::Line {
                            a: Point {
                                x: x + 10.0,
                                y: guide_start_y + 2.0,
                            },
                            b: Point {
                                x: x + 10.0,
                                y: self.cursor_y - 2.0,
                            },
                            color: hsla_to_pdf(t.border),
                            style: StrokeStyle {
                                width: 1.0,
                                ..Default::default()
                            },
                        });
                    }
                    self.advance_page();
                    guide_start_y = self.cursor_y;
                }
                self.push_op(DrawOp::FillRoundedRect {
                    rect: Rect {
                        x: inner_x,
                        y: self.cursor_y,
                        width: pill_w,
                        height: pill_h,
                    },
                    radii: CornerRadii::all(4.5),
                    color: hsla_to_pdf(t.inline_code_bg),
                });
                self.push_op(DrawOp::Text {
                    baseline: Point {
                        x: inner_x + 6.5,
                        y: self.cursor_y + 2.0 + cm.ascent,
                    },
                    line: chunk,
                });
                self.cursor_y += pill_h + 2.0;
            }
        }

        if self.cursor_y > guide_start_y + 2.0 {
            self.push_op(DrawOp::Line {
                a: Point {
                    x: x + 10.0,
                    y: guide_start_y + 2.0,
                },
                b: Point {
                    x: x + 10.0,
                    y: self.cursor_y - 2.0,
                },
                color: hsla_to_pdf(t.border),
                style: StrokeStyle {
                    width: 1.0,
                    ..Default::default()
                },
            });
        }
        self.cursor_y += 4.0;
    }

    // ------------------------------------------------------------------------
    // Callouts, BlockQuotes, Lists, RawHtml, Footnotes
    // ------------------------------------------------------------------------

    fn layout_callout(
        &mut self,
        kind: crate::theme::CalloutKind,
        title: &[Inline],
        blocks: &[Block],
        x: f32,
        w: f32,
        list_depth: usize,
    ) {
        let colors = self.theme.callout_colors(kind);
        let icon = callout_icon(kind);
        let pad_x = 18.0;
        let pad_y = 12.0;
        let inner_x = x + pad_x;
        let inner_w = (w - pad_x * 2.0).max(80.0);

        let title_flow = compute_inline_flow_with(
            title,
            &self.theme,
            self.theme.base_font_size * 0.96,
            1.4,
            colors.title,
            FontWeight::SEMIBOLD,
            (inner_w - 28.0).max(40.0),
            false,
            self.shaper,
        );

        // Keep at least the callout header + initial body line on the same page.
        self.ensure_space(pad_y * 2.0 + title_flow.total_height + 28.0);
        self.cursor_y += 8.0;

        self.push_container(
            x,
            w,
            pad_y,
            pad_y,
            ContainerChrome::Callout {
                bg: hsla_to_pdf(colors.bg),
                border: hsla_to_pdf(colors.border),
                radius: RADIUS_LG,
            },
        );

        let header_top = self.cursor_y;
        let icon_y = header_top
            + title_flow
                .lines
                .first()
                .map_or(0.0, |l| ((l.height - 20.0) * 0.5).max(0.0));
        self.push_op(DrawOp::SvgIcon {
            svg: icon.svg_bytes(),
            rect: Rect {
                x: inner_x,
                y: icon_y,
                width: 20.0,
                height: 20.0,
            },
            color: hsla_to_pdf(colors.icon),
        });
        self.emit_inline_flow(
            &title_flow,
            inner_x + 28.0,
            (inner_w - 28.0).max(40.0),
            FlowAlign::Left,
            false,
        );

        if !blocks.is_empty() {
            self.cursor_y += 7.0;
            for (idx, child) in blocks.iter().enumerate() {
                if idx > 0 {
                    self.cursor_y += 4.0;
                }
                self.layout_block(child, inner_x, inner_w, list_depth, None);
            }
        }

        self.pop_container();
        self.cursor_y += 8.0;
    }

    fn layout_blockquote(&mut self, blocks: &[Block], x: f32, w: f32, list_depth: usize) {
        let pad_l = 18.0; // 4px bar + 14px padding
        let pad_r = 14.0;
        let pad_y = 10.0;
        let inner_x = x + pad_l;
        let inner_w = (w - pad_l - pad_r).max(80.0);

        self.ensure_space(44.0);
        self.cursor_y += 8.0;

        self.push_container(
            x,
            w,
            pad_y,
            pad_y,
            ContainerChrome::BlockQuote {
                bg: hsla_to_pdf(self.theme.blockquote_bg),
                bar: hsla_to_pdf(self.theme.blockquote_bar),
                radius: RADIUS_LG,
            },
        );

        let tint = self.theme.blockquote_text;
        for (idx, child) in blocks.iter().enumerate() {
            if idx > 0 {
                self.cursor_y += 4.0;
            }
            let child_tint = matches!(child, Block::Paragraph { .. }).then_some(tint);
            self.layout_block(child, inner_x, inner_w, list_depth, child_tint);
        }

        self.pop_container();
        self.cursor_y += 8.0;
    }

    fn layout_list(
        &mut self,
        ordered_start: Option<u64>,
        items: &[ListItem],
        x: f32,
        w: f32,
        list_depth: usize,
    ) {
        let indent = if list_depth == 0 { 4.0 } else { 14.0 };
        let list_x = x + indent;
        let list_w = (w - indent).max(80.0);

        self.cursor_y += 4.0;
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                self.cursor_y += 5.0;
            }
            self.layout_list_item(
                item,
                ordered_start.map(|s| s + idx as u64),
                list_depth,
                list_x,
                list_w,
            );
        }
        self.cursor_y += 4.0;
    }

    fn layout_list_item(
        &mut self,
        item: &ListItem,
        ordered_num: Option<u64>,
        list_depth: usize,
        x: f32,
        w: f32,
    ) {
        let base_fs = self.theme.base_font_size;
        let first_line_h = base_fs * self.theme.line_height_ratio;
        self.ensure_space(first_line_h + 6.0);

        let marker_top = self.cursor_y + 4.0; // aligns with first Paragraph's 4px top margin
        let marker_w = match item.task_checked {
            Some(checked) => {
                let cb_rect = Rect {
                    x,
                    y: marker_top + (first_line_h - 17.0).max(0.0) * 0.45,
                    width: 17.0,
                    height: 17.0,
                };
                if checked {
                    self.push_op(DrawOp::FillRoundedRect {
                        rect: cb_rect,
                        radii: CornerRadii::all(RADIUS_XS),
                        color: hsla_to_pdf(self.theme.checkbox_checked_bg),
                    });
                    self.push_op(DrawOp::SvgIcon {
                        svg: MdIcon::Check.svg_bytes(),
                        rect: Rect {
                            x: cb_rect.x + 2.0,
                            y: cb_rect.y + 2.0,
                            width: 13.0,
                            height: 13.0,
                        },
                        color: hsla_to_pdf(self.theme.checkbox_checked_fg),
                    });
                } else {
                    self.push_op(DrawOp::StrokeRoundedRect {
                        rect: cb_rect,
                        radii: CornerRadii::all(RADIUS_XS),
                        color: hsla_to_pdf(self.theme.checkbox_border),
                        width: 1.0,
                    });
                }
                17.0
            }
            None => match ordered_num {
                Some(n) => {
                    let text = format!("{n}.");
                    let line = self.shaper.shape_single(
                        &text,
                        body_font_spec(&self.theme, FontWeight::MEDIUM, false),
                        (base_fs - 1.0).max(10.0),
                        self.theme.text_secondary,
                    );
                    let m = self.shaper.metrics(&line);
                    let baseline_y = marker_top
                        + (first_line_h - (m.ascent + m.descent)).max(4.0) * 0.5
                        + m.ascent;
                    self.push_op(DrawOp::Text {
                        baseline: Point { x, y: baseline_y },
                        line,
                    });
                    m.width.max(22.0)
                }
                None => {
                    let glyph = match list_depth % 3 {
                        0 => "•",
                        1 => "◦",
                        _ => "▪",
                    };
                    let line = self.shaper.shape_single(
                        glyph,
                        body_font_spec(&self.theme, FontWeight::NORMAL, false),
                        base_fs,
                        self.theme.text_muted,
                    );
                    let m = self.shaper.metrics(&line);
                    let baseline_y = marker_top
                        + (first_line_h - (m.ascent + m.descent)).max(4.0) * 0.5
                        + m.ascent;
                    self.push_op(DrawOp::Text {
                        baseline: Point { x, y: baseline_y },
                        line,
                    });
                    16.0
                }
            },
        };

        let content_x = x + marker_w + 8.0;
        let content_w = (w - marker_w - 8.0).max(60.0);
        for (bi, child) in item.blocks.iter().enumerate() {
            if bi > 0 {
                self.cursor_y += 2.0;
            }
            self.layout_block(child, content_x, content_w, list_depth + 1, None);
        }
    }

    fn layout_raw_html(&mut self, raw: &str, x: f32, w: f32) {
        let t = self.theme.clone();
        let trimmed = raw.trim_end();
        let inner_w = (w - 24.0).max(60.0);
        let mono_font = mono_font_spec(&t);
        let mut lines = Vec::new();
        for l in trimmed.split('\n') {
            let clean = l.strip_suffix('\r').unwrap_or(l);
            let run = TextRunSpec {
                text: clean.to_string(),
                font: mono_font.clone(),
                color: t.text_secondary,
                background: None,
                underline: None,
                strikethrough: None,
            };
            lines.extend(wrap_code_line_runs(&[run], 12.5, inner_w, self.shaper));
        }
        let line_h = 12.5 * 1.5;
        let header_h = 18.0;
        let min_start_h = 24.0 + header_h + line_h * lines.len().clamp(1, 2) as f32;
        self.ensure_space(min_start_h + 16.0);
        self.cursor_y += 8.0;

        let mut idx = 0usize;
        let mut is_first = true;
        while idx < lines.len() || is_first {
            let top = self.cursor_y;
            let hdr_extra = if is_first { header_h } else { 0.0 };
            let avail = (self.remaining_height() - 24.0 - hdr_extra).max(0.0);
            let mut take = (avail / line_h).floor() as usize;
            if take == 0 && !lines.is_empty() {
                if !is_first && !self.is_near_top_of_page() {
                    self.advance_page();
                    continue;
                }
                take = 1;
            }
            let end = (idx + take).min(lines.len());
            let is_last = end >= lines.len();
            let count = (end - idx).max(if is_first && lines.is_empty() { 1 } else { 0 });
            let slice_h = 24.0 + hdr_extra + (count as f32 * line_h);
            let rect = Rect {
                x,
                y: top,
                width: w,
                height: slice_h,
            };
            let radii = CornerRadii {
                tl: if is_first { RADIUS_LG } else { 0.0 },
                tr: if is_first { RADIUS_LG } else { 0.0 },
                br: if is_last { RADIUS_LG } else { 0.0 },
                bl: if is_last { RADIUS_LG } else { 0.0 },
            };
            self.push_op(DrawOp::FillRoundedRect {
                rect,
                radii,
                color: hsla_to_pdf(t.surface_subtle),
            });
            self.push_op(DrawOp::StrokeRoundedRect {
                rect,
                radii,
                color: hsla_to_pdf(t.border),
                width: 1.0,
            });

            let mut cy = top + 12.0;
            if is_first {
                let lbl = self.shaper.shape_single(
                    "HTML 原文（安全隔离，未执行）",
                    body_font_spec(&t, FontWeight::MEDIUM, false),
                    11.0,
                    t.text_muted,
                );
                let lm = self.shaper.metrics(&lbl);
                self.push_op(DrawOp::Text {
                    baseline: Point {
                        x: x + 12.0,
                        y: cy + lm.ascent,
                    },
                    line: lbl,
                });
                cy += header_h;
            }

            for shaped in &lines[idx..end] {
                let m = self.shaper.metrics(shaped);
                self.push_op(DrawOp::Text {
                    baseline: Point {
                        x: x + 12.0,
                        y: cy + m.ascent,
                    },
                    line: shaped.clone(),
                });
                cy += line_h;
            }

            self.cursor_y = top + slice_h;
            idx = end;
            is_first = false;
            if !is_last {
                self.advance_page();
            }
        }
        self.cursor_y += 8.0;
    }

    fn layout_footnotes(&mut self, footnotes: &[FootnoteDef], x: f32, w: f32) {
        self.ensure_space(64.0);
        self.cursor_y += 24.0;
        self.push_op(DrawOp::Line {
            a: Point {
                x,
                y: self.cursor_y,
            },
            b: Point {
                x: x + w,
                y: self.cursor_y,
            },
            color: hsla_to_pdf(self.theme.border),
            style: StrokeStyle {
                width: 1.0,
                ..Default::default()
            },
        });
        self.cursor_y += 14.0;

        let hdr = self.shaper.shape_single(
            "脚注",
            body_font_spec(&self.theme, FontWeight::SEMIBOLD, false),
            12.0,
            self.theme.text_muted,
        );
        let hm = self.shaper.metrics(&hdr);
        self.push_op(DrawOp::Text {
            baseline: Point {
                x,
                y: self.cursor_y + hm.ascent,
            },
            line: hdr,
        });
        self.cursor_y += hm.ascent + hm.descent + 8.0;

        for def in footnotes {
            self.ensure_space(28.0);
            let badge_line = self.shaper.shape_single(
                &def.label,
                body_font_spec(&self.theme, FontWeight::SEMIBOLD, false),
                11.5,
                self.theme.tag_text,
            );
            let bm = self.shaper.metrics(&badge_line);
            let bw = bm.width + 12.0;
            let bh = bm.ascent + bm.descent + 4.0;
            let badge_y = self.cursor_y + 6.0;
            self.push_op(DrawOp::FillRoundedRect {
                rect: Rect {
                    x,
                    y: badge_y,
                    width: bw,
                    height: bh,
                },
                radii: CornerRadii::all(RADIUS_XS),
                color: hsla_to_pdf(self.theme.tag_bg),
            });
            self.push_op(DrawOp::Text {
                baseline: Point {
                    x: x + 6.0,
                    y: badge_y + 2.0 + bm.ascent,
                },
                line: badge_line,
            });

            let body_x = x + bw + 8.0;
            let body_w = (w - bw - 8.0).max(80.0);
            for blk in &def.blocks {
                self.layout_block(blk, body_x, body_w, 0, None);
            }
            self.cursor_y += 6.0;
        }
    }

    // ------------------------------------------------------------------------
    // Tables (Shared Column Solver + Repeat Header Across Pages + Tall-Row Guard)
    // ------------------------------------------------------------------------

    fn layout_table(
        &mut self,
        alignments: &[TableAlign],
        headers: &[Vec<Inline>],
        rows: &[Vec<Vec<Inline>>],
        x: f32,
        w: f32,
    ) {
        let natural_widths =
            measure_table_column_widths_with(headers, rows, &self.theme, self.shaper);
        let col_count = natural_widths.len();
        if col_count == 0 {
            return;
        }

        // Fit columns cleanly to printable width `w` (stretch narrow tables, proportionally fit wide tables).
        let sum_w: f32 = natural_widths.iter().sum();
        let col_widths: Vec<f32> = if sum_w <= 0.0 {
            vec![w / col_count as f32; col_count]
        } else if sum_w <= w {
            natural_widths.iter().map(|cw| cw * (w / sum_w)).collect()
        } else {
            let min_col = (w / col_count as f32).min(48.0);
            let mut scaled: Vec<f32> = natural_widths
                .iter()
                .map(|cw| (cw * (w / sum_w)).max(min_col))
                .collect();
            let scaled_sum: f32 = scaled.iter().sum();
            if scaled_sum > w && scaled_sum > 0.0 {
                let factor = w / scaled_sum;
                for cw in &mut scaled {
                    *cw *= factor;
                }
            }
            scaled
        };

        let cell_fs = (self.theme.base_font_size - 1.5).max(10.0);
        let cell_pad_x = TABLE_CELL_PAD_X * 0.5; // 12.0 px each side
        let header_pad_y = 9.0;
        let row_pad_y = 8.0;

        // Measure header cells
        let header_cells: Vec<FlowLayout<PdfShapedLine>> = if headers.is_empty() {
            Vec::new()
        } else {
            (0..col_count)
                .map(|c| {
                    let cell = headers.get(c).map(Vec::as_slice).unwrap_or(&[]);
                    compute_inline_flow_with(
                        cell,
                        &self.theme,
                        cell_fs,
                        1.45,
                        self.theme.text_heading,
                        FontWeight::SEMIBOLD,
                        (col_widths[c] - cell_pad_x * 2.0).max(20.0),
                        false,
                        self.shaper,
                    )
                })
                .collect()
        };
        let header_h = if header_cells.is_empty() {
            0.0
        } else {
            header_cells
                .iter()
                .map(|f| f.total_height)
                .fold(0.0_f32, f32::max)
                + header_pad_y * 2.0
        };

        // Measure body rows
        let mut measured_rows: Vec<(Vec<FlowLayout<PdfShapedLine>>, f32)> =
            Vec::with_capacity(rows.len());
        for row in rows {
            let cells: Vec<FlowLayout<PdfShapedLine>> = (0..col_count)
                .map(|c| {
                    let cell = row.get(c).map(Vec::as_slice).unwrap_or(&[]);
                    compute_inline_flow_with(
                        cell,
                        &self.theme,
                        cell_fs,
                        1.5,
                        self.theme.text_primary,
                        FontWeight::NORMAL,
                        (col_widths[c] - cell_pad_x * 2.0).max(20.0),
                        false,
                        self.shaper,
                    )
                })
                .collect();
            let rh = cells.iter().map(|f| f.total_height).fold(0.0_f32, f32::max) + row_pad_y * 2.0;
            measured_rows.push((cells, rh));
        }

        let first_row_h = measured_rows.first().map_or(0.0, |(_, h)| *h);
        if self.remaining_height() < header_h + first_row_h.min(80.0) + 20.0
            && !self.is_near_top_of_page()
        {
            self.advance_page();
        }
        self.cursor_y += 10.0;

        // Paginate rows into table slices (repeating header on continuation pages, AND slicing
        // rows taller than a page line-by-line across pages so zero visible content is ever lost!).
        struct RowSlice {
            global_row: usize,
            col_ranges: Vec<(usize, usize)>,
            height: f32,
            is_row_end: bool,
        }

        let mut r_idx = 0usize;
        let mut cell_cursors: Vec<usize> = vec![0; col_count];
        let mut is_first_slice = true;

        loop {
            let slice_top = self.cursor_y;
            let show_header = !header_cells.is_empty();
            let mut slice_h = if show_header { header_h } else { 0.0 };
            let mut page_rows: Vec<RowSlice> = Vec::new();
            let page_avail = self.remaining_height();

            while r_idx < measured_rows.len() {
                let (ref cells, full_rh) = measured_rows[r_idx];
                let at_row_start = cell_cursors.iter().all(|&c| c == 0);

                if at_row_start && slice_h + full_rh <= page_avail {
                    let col_ranges: Vec<(usize, usize)> =
                        cells.iter().map(|f| (0, f.lines.len())).collect();
                    page_rows.push(RowSlice {
                        global_row: r_idx,
                        col_ranges,
                        height: full_rh,
                        is_row_end: true,
                    });
                    slice_h += full_rh;
                    r_idx += 1;
                    continue;
                }

                // If the whole row can fit on a fresh page (with header), break cleanly before starting it.
                if at_row_start
                    && page_rows.is_empty()
                    && !self.is_near_top_of_page()
                    && (if show_header { header_h } else { 0.0 }) + full_rh
                        <= self.fresh_page_body_height()
                {
                    break;
                }
                if at_row_start && !page_rows.is_empty() {
                    break;
                }

                // Tall row (or continuation of a tall row): slice each column's remaining visual
                // lines to fit inside the remaining vertical space on this page!
                let avail_row_h = (page_avail - slice_h).max(0.0);
                let avail_inner_h = (avail_row_h - row_pad_y * 2.0).max(0.0);
                let mut col_ranges = Vec::with_capacity(col_count);
                let mut max_col_h = 0.0_f32;
                let mut any_taken = false;

                for (c_idx, flow) in cells.iter().enumerate() {
                    let start_l = cell_cursors[c_idx].min(flow.lines.len());
                    let mut end_l = start_l;
                    let mut col_h = 0.0_f32;
                    while end_l < flow.lines.len() {
                        let lh = flow.lines[end_l].height;
                        if col_h + lh <= avail_inner_h {
                            col_h += lh;
                            end_l += 1;
                        } else {
                            break;
                        }
                    }
                    // Guarantee strict forward progress if at top of a fresh page and even 1 line is taller.
                    if end_l == start_l
                        && start_l < flow.lines.len()
                        && page_rows.is_empty()
                        && self.is_near_top_of_page()
                    {
                        col_h += flow.lines[start_l].height;
                        end_l = start_l + 1;
                    }
                    if end_l > start_l {
                        any_taken = true;
                    }
                    max_col_h = max_col_h.max(col_h);
                    col_ranges.push((start_l, end_l));
                }

                if !any_taken {
                    break;
                }

                for (c_idx, &(_, end_l)) in col_ranges.iter().enumerate() {
                    cell_cursors[c_idx] = end_l;
                }
                let row_done = cells
                    .iter()
                    .enumerate()
                    .all(|(c_idx, f)| cell_cursors[c_idx] >= f.lines.len());
                let part_h = max_col_h + row_pad_y * 2.0;
                page_rows.push(RowSlice {
                    global_row: r_idx,
                    col_ranges,
                    height: part_h,
                    is_row_end: row_done,
                });
                slice_h += part_h;

                if row_done {
                    r_idx += 1;
                    cell_cursors.fill(0);
                } else {
                    break;
                }
            }

            if page_rows.is_empty() && !measured_rows.is_empty() {
                self.advance_page();
                continue;
            }

            let is_last_slice = r_idx >= measured_rows.len();
            let slice_rect = Rect {
                x,
                y: slice_top,
                width: w,
                height: slice_h,
            };
            let outer_radii = CornerRadii {
                tl: if is_first_slice { RADIUS_LG } else { 0.0 },
                tr: if is_first_slice { RADIUS_LG } else { 0.0 },
                br: if is_last_slice { RADIUS_LG } else { 0.0 },
                bl: if is_last_slice { RADIUS_LG } else { 0.0 },
            };

            // Table slice background
            self.push_op(DrawOp::FillRoundedRect {
                rect: slice_rect,
                radii: outer_radii,
                color: hsla_to_pdf(self.theme.bg),
            });

            let mut cur_y = slice_top;

            // Header row
            if show_header {
                let h_rect = Rect {
                    x,
                    y: cur_y,
                    width: w,
                    height: header_h,
                };
                self.push_op(DrawOp::FillRoundedRect {
                    rect: h_rect,
                    radii: CornerRadii {
                        tl: outer_radii.tl,
                        tr: outer_radii.tr,
                        br: if page_rows.is_empty() {
                            outer_radii.br
                        } else {
                            0.0
                        },
                        bl: if page_rows.is_empty() {
                            outer_radii.bl
                        } else {
                            0.0
                        },
                    },
                    color: hsla_to_pdf(self.theme.table_header_bg),
                });
                if !page_rows.is_empty() {
                    self.push_op(DrawOp::BorderBottom {
                        rect: h_rect,
                        color: hsla_to_pdf(self.theme.table_border),
                        width: 1.0,
                    });
                }
                let mut cx = x;
                for (c_idx, flow) in header_cells.iter().enumerate() {
                    let cw = col_widths[c_idx];
                    if c_idx > 0 {
                        self.push_op(DrawOp::Line {
                            a: Point { x: cx, y: cur_y },
                            b: Point {
                                x: cx,
                                y: cur_y + header_h,
                            },
                            color: hsla_to_pdf(self.theme.border_subtle),
                            style: StrokeStyle {
                                width: 1.0,
                                ..Default::default()
                            },
                        });
                    }
                    let align = to_flow_align(alignments.get(c_idx).copied().unwrap_or_default());
                    self.emit_inline_flow_at(
                        flow,
                        cx + cell_pad_x,
                        cur_y + header_pad_y,
                        (cw - cell_pad_x * 2.0).max(8.0),
                        align,
                    );
                    cx += cw;
                }
                cur_y += header_h;
            }

            // Body row slices on this page
            let row_slice_count = page_rows.len();
            for (pos, rslice) in page_rows.iter().enumerate() {
                let is_last_in_slice = pos + 1 == row_slice_count;
                let r_rect = Rect {
                    x,
                    y: cur_y,
                    width: w,
                    height: rslice.height,
                };
                if rslice.global_row % 2 == 1 {
                    self.push_op(DrawOp::FillRoundedRect {
                        rect: r_rect,
                        radii: CornerRadii {
                            tl: 0.0,
                            tr: 0.0,
                            br: if is_last_in_slice {
                                outer_radii.br
                            } else {
                                0.0
                            },
                            bl: if is_last_in_slice {
                                outer_radii.bl
                            } else {
                                0.0
                            },
                        },
                        color: hsla_to_pdf(self.theme.table_row_alt_bg),
                    });
                }
                if !is_last_in_slice && rslice.is_row_end {
                    self.push_op(DrawOp::BorderBottom {
                        rect: r_rect,
                        color: hsla_to_pdf(self.theme.border_subtle),
                        width: 1.0,
                    });
                }
                let cells = &measured_rows[rslice.global_row].0;
                let mut cx = x;
                for (c_idx, flow) in cells.iter().enumerate() {
                    let cw = col_widths[c_idx];
                    if c_idx > 0 {
                        self.push_op(DrawOp::Line {
                            a: Point { x: cx, y: cur_y },
                            b: Point {
                                x: cx,
                                y: cur_y + rslice.height,
                            },
                            color: hsla_to_pdf(self.theme.border_subtle),
                            style: StrokeStyle {
                                width: 1.0,
                                ..Default::default()
                            },
                        });
                    }
                    let align = to_flow_align(alignments.get(c_idx).copied().unwrap_or_default());
                    let (start_l, end_l) = rslice.col_ranges[c_idx];
                    let mut ly = cur_y + row_pad_y;
                    for line in &flow.lines[start_l..end_l] {
                        self.emit_visual_line(
                            line,
                            cx + cell_pad_x,
                            ly,
                            (cw - cell_pad_x * 2.0).max(8.0),
                            align,
                        );
                        ly += line.height;
                    }
                    cx += cw;
                }
                cur_y += rslice.height;
            }

            // Outer border
            self.push_op(DrawOp::StrokeRoundedRect {
                rect: slice_rect,
                radii: outer_radii,
                color: hsla_to_pdf(self.theme.table_border),
                width: 1.0,
            });

            self.cursor_y = slice_top + slice_h;
            is_first_slice = false;

            if is_last_slice {
                break;
            }
            self.advance_page();
        }

        self.cursor_y += 10.0;
    }

    // ------------------------------------------------------------------------
    // Shared InlineFlow Rendering (Line-by-Line Paginated & Fixed-Origin)
    // ------------------------------------------------------------------------

    fn emit_inline_flow(
        &mut self,
        flow: &FlowLayout<PdfShapedLine>,
        x: f32,
        box_w: f32,
        align: FlowAlign,
        allow_page_break: bool,
    ) {
        if flow.lines.is_empty() {
            return;
        }
        for line in &flow.lines {
            if allow_page_break
                && self.remaining_height() < line.height
                && !self.is_near_top_of_page()
            {
                self.advance_page();
            }
            let line_top = self.cursor_y;
            self.emit_visual_line(line, x, line_top, box_w, align);
            self.cursor_y += line.height;
        }
    }

    fn emit_inline_flow_at(
        &mut self,
        flow: &FlowLayout<PdfShapedLine>,
        x: f32,
        top_y: f32,
        box_w: f32,
        align: FlowAlign,
    ) {
        for line in &flow.lines {
            self.emit_visual_line(line, x, top_y + line.y_top, box_w, align);
        }
    }

    fn emit_visual_line(
        &mut self,
        line: &VisualLine<PdfShapedLine>,
        x: f32,
        line_top: f32,
        box_w: f32,
        align: FlowAlign,
    ) {
        let align_dx = match align {
            FlowAlign::Left => 0.0,
            FlowAlign::Center => ((box_w - line.content_width) * 0.5).max(0.0),
            FlowAlign::Right => (box_w - line.content_width).max(0.0),
        };
        let baseline_offset_in_line = line.baseline_y - line.y_top;
        let line_baseline_y = line_top + baseline_offset_in_line;

        for item in &line.items {
            let item_x = x + align_dx + item.x;
            match &item.kind {
                PlacedKind::ShapedText {
                    shaped,
                    baseline_shift,
                } => {
                    let bl_y = line_baseline_y + *baseline_shift;
                    self.push_op(DrawOp::Text {
                        baseline: Point { x: item_x, y: bl_y },
                        line: shaped.clone(),
                    });

                    // Register clickable PDF link annotations matching preview's full visual line height.
                    if let Some(InlineAction::Link { url, is_external }) = &item.action {
                        let link_rect = Rect {
                            x: item_x,
                            y: line_top,
                            width: item.width.max(1.0),
                            height: line.height.max(10.0),
                        };
                        if *is_external {
                            self.links.push(DeferredLink {
                                page_idx: self.current_page,
                                rect: link_rect,
                                target: DeferredLinkTarget::Uri(url.clone()),
                            });
                        } else if let Some(anchor) = url.strip_prefix('#') {
                            self.links.push(DeferredLink {
                                page_idx: self.current_page,
                                rect: link_rect,
                                target: DeferredLinkTarget::Anchor(percent_decode_utf8(anchor)),
                            });
                        }
                    }
                }
                PlacedKind::Pill {
                    shaped,
                    text_ascent,
                    text_descent,
                    bg,
                    border,
                    radius,
                    pad_x,
                    pad_y,
                    baseline_shift,
                    ..
                } => {
                    let bl_y = line_baseline_y + *baseline_shift;
                    let text_h = *text_ascent + *text_descent;
                    let pill_h = text_h + pad_y * 2.0;
                    let pill_top = bl_y - *text_ascent - pad_y;
                    let pill_rect = Rect {
                        x: item_x,
                        y: pill_top,
                        width: item.width,
                        height: pill_h,
                    };
                    let clamped_r = radius.min(pill_h * 0.5).min(item.width * 0.5);
                    self.push_op(DrawOp::FillRoundedRect {
                        rect: pill_rect,
                        radii: CornerRadii::all(clamped_r),
                        color: hsla_to_pdf(*bg),
                    });
                    if let Some(bc) = border {
                        self.push_op(DrawOp::StrokeRoundedRect {
                            rect: pill_rect,
                            radii: CornerRadii::all(clamped_r),
                            color: hsla_to_pdf(*bc),
                            width: 1.0,
                        });
                    }
                    self.push_op(DrawOp::Text {
                        baseline: Point {
                            x: item_x + pad_x,
                            y: bl_y,
                        },
                        line: shaped.clone(),
                    });
                }
                PlacedKind::Math { mbox } => {
                    let mut ops = Vec::new();
                    emit_math_box_ops(mbox, item_x, line_baseline_y, &mut ops);
                    let page = self.current_page_mut();
                    page.has_content = true;
                    page.content.extend(ops);
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Final PDF Emission
    // ------------------------------------------------------------------------

    fn write_pdf(self, font_book: &FontBook, out: impl Write) -> PdfResult<PdfExportSummary> {
        let mut meta = self.options.metadata.clone();
        if meta.creator.is_empty() {
            meta.creator = "Weftleaf".to_string();
        }
        if meta.title.is_empty()
            && let Some(title) = &self.options.document_title
        {
            meta.title = title.clone();
        }

        let mut pdf = PdfDocument::new(meta);

        // Register all embedded images once.
        let mut image_ids = Vec::with_capacity(self.registered_images.len());
        for img in self.registered_images {
            let id = match img {
                RegisteredImage::Jpeg {
                    bytes,
                    width,
                    height,
                } => pdf.register_jpeg(bytes, width, height)?,
                RegisteredImage::Rgba {
                    pixels,
                    width,
                    height,
                } => pdf.register_rgba(pixels, width, height)?,
            };
            image_ids.push(id);
        }

        // Create pages and replay underlay + content ops.
        let total_pages = self.pages.len();
        let mut page_ids: Vec<PageId> = Vec::with_capacity(total_pages);
        let mut page_heights: Vec<f32> = Vec::with_capacity(total_pages);
        let bg_color = hsla_to_pdf(self.theme.bg);

        for (p_idx, mut page_buf) in self.pages.into_iter().enumerate() {
            let actual_h = if self.continuous {
                (page_buf.used_bottom_y + self.margin_bottom)
                    .clamp(240.0, MAX_CONTINUOUS_PAGE_HEIGHT_PX)
            } else {
                self.page_height
            };
            let page_id = pdf.add_page(self.page_width, actual_h)?;
            page_ids.push(page_id);
            page_heights.push(actual_h);

            let canvas = pdf.page_canvas(page_id)?;
            // 1. Solid paper/dark background filling the entire page.
            canvas.fill_rect(
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: self.page_width,
                    height: actual_h,
                },
                bg_color,
            )?;

            // 2. Container underlays (sorted shallowest -> deepest).
            page_buf.underlays.sort_by_key(|(depth, _)| *depth);
            for (_, ops) in &page_buf.underlays {
                replay_ops(canvas, ops, &image_ids)?;
            }

            // 3. Foreground page content.
            replay_ops(canvas, &page_buf.content, &image_ids)?;

            // 4. Optional page number footer (for fixed pages).
            if !self.continuous && self.options.show_page_numbers {
                let label = format!("第 {} / {} 页", p_idx + 1, total_pages);
                let footer_line = self.shaper.shape_single(
                    &label,
                    body_font_spec(&self.theme, FontWeight::NORMAL, false),
                    10.5,
                    self.theme.text_muted,
                );
                let fm = self.shaper.metrics(&footer_line);
                let fx = (self.page_width - fm.width) * 0.5;
                let fy = actual_h - (self.margin_bottom * 0.45).clamp(16.0, 32.0);
                canvas.text(Point { x: fx, y: fy }, &footer_line)?;
            }
        }

        // Emit bookmarks (/Outlines).
        let mut outline_count = 0usize;
        for ol in self.outlines {
            if let Some(&page_id) = page_ids.get(ol.page_idx) {
                let clamped_y = ol.y_px.clamp(0.0, page_heights[ol.page_idx]);
                if pdf
                    .add_outline(ol.title, ol.level, page_id, clamped_y)
                    .is_ok()
                {
                    outline_count += 1;
                }
            }
        }

        // Emit link annotations (both external URIs and resolved internal heading anchors).
        let mut link_count = 0usize;
        for link in self.links {
            let Some(&src_page) = page_ids.get(link.page_idx) else {
                continue;
            };
            let target = match link.target {
                DeferredLinkTarget::Uri(uri) => Some(LinkTarget::Uri(uri)),
                DeferredLinkTarget::Anchor(raw) => {
                    let key_exact = raw.trim().to_lowercase();
                    let key_slug = slugify_heading(&raw);
                    self.anchors
                        .get(&key_exact)
                        .or_else(|| self.anchors.get(&key_slug))
                        .and_then(|&(dst_idx, dst_y)| {
                            page_ids.get(dst_idx).map(|&dst_page| LinkTarget::PageDest {
                                page: dst_page,
                                y_px: dst_y.clamp(0.0, page_heights[dst_idx]),
                            })
                        })
                }
            };
            if let Some(t) = target
                && pdf.add_link(src_page, link.rect, t).is_ok()
            {
                link_count += 1;
            }
        }

        // Check shaping errors AFTER all text (including page-number footers) has been shaped.
        self.shaper.take_error()?;
        pdf.finish(font_book, out)?;

        Ok(PdfExportSummary {
            page_count: total_pages,
            outline_count,
            link_count,
            image_count: image_ids.len(),
        })
    }
}

// ============================================================================
// MathBox & MermaidCanvas -> DrawOp Translators
// ============================================================================

fn emit_math_box_ops(math_box: &MathBox<PdfShapedLine>, ox: f32, by: f32, out: &mut Vec<DrawOp>) {
    for op in &math_box.ops {
        match op {
            MathDrawOp::Glyph {
                x,
                baseline_y,
                shaped,
            } => {
                out.push(DrawOp::Text {
                    baseline: Point {
                        x: ox + *x,
                        y: by + *baseline_y,
                    },
                    line: shaped.clone(),
                });
            }
            MathDrawOp::Rect {
                x,
                y,
                width,
                height,
                fill,
                border_color,
                border_width,
                corner_radius,
            } => {
                let rect = Rect {
                    x: ox + *x,
                    y: by + *y,
                    width: *width,
                    height: *height,
                };
                if let Some(fc) = fill
                    && fc.a > 0.001
                {
                    if *corner_radius > 0.01 {
                        out.push(DrawOp::FillRoundedRect {
                            rect,
                            radii: CornerRadii::all(*corner_radius),
                            color: hsla_to_pdf(*fc),
                        });
                    } else {
                        out.push(DrawOp::FillRect {
                            rect,
                            color: hsla_to_pdf(*fc),
                        });
                    }
                }
                if let Some(bc) = border_color
                    && *border_width > 0.01
                    && bc.a > 0.001
                {
                    if *corner_radius > 0.01 {
                        out.push(DrawOp::StrokeRoundedRect {
                            rect,
                            radii: CornerRadii::all(*corner_radius),
                            color: hsla_to_pdf(*bc),
                            width: *border_width,
                        });
                    } else {
                        out.push(DrawOp::StrokeRect {
                            rect,
                            color: hsla_to_pdf(*bc),
                            width: *border_width,
                        });
                    }
                }
            }
            MathDrawOp::Stroke { cmds, width, color } => {
                let pdf_cmds: Vec<PdfPathCmd> = cmds
                    .iter()
                    .map(|cmd| match *cmd {
                        MathPathCmd::MoveTo(x, y) => PdfPathCmd::MoveTo(ox + x, by + y),
                        MathPathCmd::LineTo(x, y) => PdfPathCmd::LineTo(ox + x, by + y),
                        MathPathCmd::QuadTo {
                            to_x,
                            to_y,
                            ctrl_x,
                            ctrl_y,
                        } => PdfPathCmd::QuadTo {
                            ctrl_x: ox + ctrl_x,
                            ctrl_y: by + ctrl_y,
                            to_x: ox + to_x,
                            to_y: by + to_y,
                        },
                    })
                    .collect();
                out.push(DrawOp::StrokePath {
                    cmds: pdf_cmds,
                    color: hsla_to_pdf(*color),
                    style: StrokeStyle {
                        width: *width,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Default::default()
                    },
                });
            }
        }
    }
}

fn emit_mermaid_canvas_ops(
    canvas: &MermaidCanvas<PdfShapedLine>,
    shaper: &PdfTextShaper<'_>,
    out: &mut Vec<DrawOp>,
) {
    for op in &canvas.ops {
        match op {
            CanvasOp::Quad {
                x,
                y,
                width,
                height,
                fill,
                border_color,
                border_width,
                corner_radius,
            } => {
                let rect = Rect {
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                };
                let r = (*corner_radius).min(*width * 0.5).min(*height * 0.5);
                if fill.a > 0.001 {
                    if r > 0.01 {
                        out.push(DrawOp::FillRoundedRect {
                            rect,
                            radii: CornerRadii::all(r),
                            color: hsla_to_pdf(*fill),
                        });
                    } else {
                        out.push(DrawOp::FillRect {
                            rect,
                            color: hsla_to_pdf(*fill),
                        });
                    }
                }
                if *border_width > 0.01 && border_color.a > 0.001 {
                    if r > 0.01 {
                        out.push(DrawOp::StrokeRoundedRect {
                            rect,
                            radii: CornerRadii::all(r),
                            color: hsla_to_pdf(*border_color),
                            width: *border_width,
                        });
                    } else {
                        out.push(DrawOp::StrokeRect {
                            rect,
                            color: hsla_to_pdf(*border_color),
                            width: *border_width,
                        });
                    }
                }
            }
            CanvasOp::FillPath { cmds, color } => {
                if color.a > 0.001 {
                    out.push(DrawOp::FillPath {
                        cmds: convert_mermaid_path(cmds),
                        color: hsla_to_pdf(*color),
                    });
                }
            }
            CanvasOp::StrokePath {
                cmds,
                width,
                color,
                dash,
            } => {
                if *width > 0.01 && color.a > 0.001 {
                    let mut style = match dash {
                        Some((on, off)) => StrokeStyle::dashed(*on, *off),
                        None => StrokeStyle::default(),
                    };
                    style.width = *width;
                    style.line_cap = LineCap::Round;
                    style.line_join = LineJoin::Round;
                    out.push(DrawOp::StrokePath {
                        cmds: convert_mermaid_path(cmds),
                        color: hsla_to_pdf(*color),
                        style,
                    });
                }
            }
            CanvasOp::Text {
                x,
                y,
                shaped,
                line_height,
            } => {
                // Match GPUI `ShapedLine::paint` vertical centering inside `line_height`:
                // baseline = y + (line_height - (ascent + descent)) / 2 + ascent
                let m = shaper.metrics(shaped);
                let extra = (*line_height - (m.ascent + m.descent)) * 0.5;
                let baseline_y = *y + extra + m.ascent;
                out.push(DrawOp::Text {
                    baseline: Point {
                        x: *x,
                        y: baseline_y,
                    },
                    line: shaped.clone(),
                });
            }
        }
    }
}

fn convert_mermaid_path(cmds: &[DrawCmd]) -> Vec<PdfPathCmd> {
    cmds.iter()
        .map(|cmd| match *cmd {
            DrawCmd::MoveTo(x, y) => PdfPathCmd::MoveTo(x, y),
            DrawCmd::LineTo(x, y) => PdfPathCmd::LineTo(x, y),
            DrawCmd::QuadTo {
                ctrl_x,
                ctrl_y,
                to_x,
                to_y,
            } => PdfPathCmd::QuadTo {
                ctrl_x,
                ctrl_y,
                to_x,
                to_y,
            },
            DrawCmd::CubicTo {
                c1_x,
                c1_y,
                c2_x,
                c2_y,
                to_x,
                to_y,
            } => PdfPathCmd::CubicTo {
                ctrl1_x: c1_x,
                ctrl1_y: c1_y,
                ctrl2_x: c2_x,
                ctrl2_y: c2_y,
                to_x,
                to_y,
            },
            DrawCmd::Close => PdfPathCmd::Close,
        })
        .collect()
}

// ============================================================================
// Syntax Highlight & Code Soft-Wrapping Helpers
// ============================================================================

fn build_highlighted_runs(
    line_text: &str,
    spans: &[(std::ops::Range<usize>, TokenKind)],
    syntax: &crate::theme::SyntaxTheme,
    mono_font: &FontSpec,
) -> Vec<TextRunSpec> {
    if line_text.is_empty() {
        return vec![TextRunSpec {
            text: " ".to_string(),
            font: mono_font.clone(),
            color: syntax.plain,
            background: None,
            underline: None,
            strikethrough: None,
        }];
    }

    let mut runs = Vec::new();
    let mut cursor = 0usize;
    for (range, kind) in spans {
        let start = range.start.min(line_text.len());
        let end = range.end.min(line_text.len());
        if start > cursor && line_text.is_char_boundary(cursor) && line_text.is_char_boundary(start)
        {
            runs.push(TextRunSpec {
                text: line_text[cursor..start].to_string(),
                font: mono_font.clone(),
                color: syntax.plain,
                background: None,
                underline: None,
                strikethrough: None,
            });
        }
        if end > start && line_text.is_char_boundary(start) && line_text.is_char_boundary(end) {
            let style = kind.highlight_style(syntax);
            let mut font = mono_font.clone();
            if style.font_style == Some(gpui_kit::FontStyle::Italic) {
                font.italic = true;
            }
            if let Some(weight) = style.font_weight {
                font.weight = weight;
            }
            runs.push(TextRunSpec {
                text: line_text[start..end].to_string(),
                font,
                color: style.color.unwrap_or(syntax.plain),
                background: None,
                underline: None,
                strikethrough: None,
            });
            cursor = end;
        }
    }
    if cursor < line_text.len() && line_text.is_char_boundary(cursor) {
        runs.push(TextRunSpec {
            text: line_text[cursor..].to_string(),
            font: mono_font.clone(),
            color: syntax.plain,
            background: None,
            underline: None,
            strikethrough: None,
        });
    }
    runs
}

/// Soft-wraps syntax-highlighted monospace runs to fit within `max_width` so long code lines
/// never clip in fixed-width PDF pages.
fn wrap_code_line_runs(
    runs: &[TextRunSpec],
    font_size: f32,
    max_width: f32,
    shaper: &PdfTextShaper<'_>,
) -> Vec<PdfShapedLine> {
    let mut out = Vec::new();
    let mut cur_runs: Vec<TextRunSpec> = Vec::new();
    let mut cur_w = 0.0_f32;

    for run in runs {
        let mut piece = String::new();
        for ch in run.text.chars() {
            let mut ch_buf = [0u8; 4];
            let ch_str = ch.encode_utf8(&mut ch_buf);
            let ch_line = shaper.shape_single(ch_str, run.font.clone(), font_size, run.color);
            let ch_w = shaper.metrics(&ch_line).width;

            if cur_w + ch_w > max_width && (!piece.is_empty() || !cur_runs.is_empty()) {
                if !piece.is_empty() {
                    cur_runs.push(TextRunSpec {
                        text: std::mem::take(&mut piece),
                        font: run.font.clone(),
                        color: run.color,
                        background: run.background,
                        underline: run.underline,
                        strikethrough: run.strikethrough,
                    });
                }
                out.push(shaper.shape_runs(&cur_runs, font_size));
                cur_runs.clear();
                cur_w = 0.0;
            }
            piece.push(ch);
            cur_w += ch_w;
        }
        if !piece.is_empty() {
            cur_runs.push(TextRunSpec {
                text: piece,
                font: run.font.clone(),
                color: run.color,
                background: run.background,
                underline: run.underline,
                strikethrough: run.strikethrough,
            });
        }
    }

    if !cur_runs.is_empty() || out.is_empty() {
        out.push(shaper.shape_runs(&cur_runs, font_size));
    }
    out
}

fn truncate_line_to_width(
    text: &str,
    font: FontSpec,
    font_size: f32,
    color: Hsla,
    max_width: f32,
    shaper: &PdfTextShaper<'_>,
) -> PdfShapedLine {
    let full = shaper.shape_single(text, font.clone(), font_size, color);
    if shaper.metrics(&full).width <= max_width {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    let mut best = shaper.shape_single("…", font.clone(), font_size, color);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let mut cand: String = chars[..mid].iter().collect();
        cand.push('…');
        let shaped = shaper.shape_single(&cand, font.clone(), font_size, color);
        if shaper.metrics(&shaped).width <= max_width {
            best = shaped;
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    best
}

fn percent_decode_utf8(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            decoded.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| raw.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Computes visual `(width, height)` for a JPEG, swapping axes for EXIF orientations 5–8 so
/// portrait smartphone photos keep their upright aspect ratio when `weftleaf-pdf` rotates them.
fn jpeg_display_dimensions(bytes: &[u8], width: u32, height: u32) -> (u32, u32) {
    if matches!(read_jpeg_exif_orientation(bytes), Some(5..=8)) {
        (height, width)
    } else {
        (width, height)
    }
}

fn read_jpeg_exif_orientation(bytes: &[u8]) -> Option<u16> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if i + 2 > bytes.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        let seg = &bytes[i + 2..i + seg_len];
        if marker == 0xE1 && seg.len() >= 14 && &seg[..6] == b"Exif\0\0" {
            let tiff = &seg[6..];
            let le = match &tiff[..2] {
                b"II" => true,
                b"MM" => false,
                _ => return None,
            };
            let u16_at = |off: usize| -> Option<u16> {
                let s = tiff.get(off..off + 2)?;
                Some(if le {
                    u16::from_le_bytes([s[0], s[1]])
                } else {
                    u16::from_be_bytes([s[0], s[1]])
                })
            };
            let u32_at = |off: usize| -> Option<u32> {
                let s = tiff.get(off..off + 4)?;
                Some(if le {
                    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
                } else {
                    u32::from_be_bytes([s[0], s[1], s[2], s[3]])
                })
            };
            let ifd0 = u32_at(4)? as usize;
            let count = u16_at(ifd0)? as usize;
            for e in 0..count {
                let entry_off = ifd0 + 2 + e * 12;
                if u16_at(entry_off)? == 0x0112 {
                    return u16_at(entry_off + 8);
                }
            }
        }
        i += seg_len;
    }
    None
}

fn to_flow_align(a: TableAlign) -> FlowAlign {
    match a {
        TableAlign::Left => FlowAlign::Left,
        TableAlign::Center => FlowAlign::Center,
        TableAlign::Right => FlowAlign::Right,
    }
}

fn slugify_heading(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_dash = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() || ch == '-' || ch == '_' {
            if !last_dash && !out.is_empty() {
                out.push('-');
                last_dash = true;
            }
        } else if ch.is_alphanumeric() || !ch.is_ascii() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            last_dash = false;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_comprehensive_markdown_note_to_valid_pdf_with_outlines_and_links() {
        let md = r#"---
title: PDF 导出综合验证
tags: [笺织, LaTeX, Mermaid]
aliases: [Export Spec]
---

# 第一章：排版与数学公式

正文支持 **粗体**、*斜体*、~~删除线~~、==高亮文本==、`inline_code()`、行内公式 $E = mc^2$ 与 #标签，以及 [外部链接](https://example.com) 和 [跳转第二节](#第二章图表与表格)[^1]。

$$
\boxed{\int_0^{\infty} e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}}
$$

> [!tip] 核心提示
> 支持多级 Callout 与嵌套公式 $\sum_{i=1}^n i = \frac{n(n+1)}{2}$。

> 普通引用块，保持与软件内预览一致的左侧色条与淡色背景。

- [x] 已完成任务
- [ ] 待办任务
  1. 嵌套有序条目一
  2. 嵌套有序条目二

## 第二章：图表与表格

```mermaid
flowchart LR
  A[编辑 Markdown] --> B{导出 PDF}
  B -->|矢量| C((与预览一致))
```

```rust
pub fn greet(name: &str) -> String {
    format!("你好, {name}!")
}
```

| 模块 | 渲染内容 | 状态 |
| :--- | :---: | ---: |
| 数学 | $\frac{a+b}{c}$ | 完成 |
| 代码 | `Cascadia Mono` | 完成 |

---

[^1]: 这是文末脚注内容。
"#;
        let doc = MarkdownDocument::parse(md);
        let theme = MarkdownTheme::light();
        let fonts = FontBook::system().expect("system fonts available");

        // Fixed A4 export
        let opts = PdfExportOptions {
            document_title: Some("PDF 导出综合验证".to_string()),
            ..Default::default()
        };
        let (bytes, summary) =
            export_markdown_to_pdf_bytes(&doc, &theme, &opts, &fonts).expect("A4 PDF export");
        assert!(bytes.starts_with(b"%PDF-1.7"));
        assert!(
            bytes.len() > 2_000,
            "PDF should contain embedded font subsets & vectors"
        );
        assert!(summary.page_count >= 1);
        assert_eq!(summary.outline_count, 2);
        assert!(summary.link_count >= 2);

        // Continuous dark theme export
        let dark_theme = MarkdownTheme::dark();
        let cont_opts = PdfExportOptions {
            page_size: PdfPageSize::Continuous,
            document_title: Some("PDF 导出综合验证".to_string()),
            ..Default::default()
        };
        let (dark_bytes, dark_summary) =
            export_markdown_to_pdf_bytes(&doc, &dark_theme, &cont_opts, &fonts)
                .expect("Continuous dark PDF export");
        assert!(dark_bytes.starts_with(b"%PDF-1.7"));
        assert_eq!(dark_summary.page_count, 1);
    }

    #[test]
    fn tall_table_row_never_loops_infinitely() {
        let mut big_cell = String::new();
        for i in 0..90 {
            big_cell.push_str(&format!(
                "这是很长的单元格文本第{i}段，用于测试超过一整页高度的表格行。"
            ));
        }
        big_cell.push_str(" END_OF_TALL_ROW_SENTINEL_999");
        let md =
            format!("| 列A | 列B |\n| --- | --- |\n| 简短 | {big_cell} |\n| 第二行 | 正常结束 |\n");
        let doc = MarkdownDocument::parse(&md);
        let theme = MarkdownTheme::light();
        let fonts = FontBook::system().expect("system fonts available");
        let opts = PdfExportOptions {
            page_size: PdfPageSize::A5,
            ..Default::default()
        };
        let (bytes, summary) =
            export_markdown_to_pdf_bytes(&doc, &theme, &opts, &fonts).expect("tall row export");
        assert!(bytes.starts_with(b"%PDF-1.7"));
        assert!(
            summary.page_count >= 2,
            "tall row should slice cleanly across >= 2 pages, got {}",
            summary.page_count
        );
    }

    #[test]
    fn percent_encoded_anchors_and_image_xobject_dedup() {
        let md = r#"# Top

See [Section A B](#Section%20A%20B) and [中文标题](#%E4%B8%AD%E6%96%87%E6%A0%87%E9%A2%98).

![One](img.png)

![Two](img.png)

![Three](img.png)

## Section A B

## 中文标题
"#;
        let doc = MarkdownDocument::parse(md);
        let theme = MarkdownTheme::light();
        let fonts = FontBook::system().expect("system fonts available");
        let mut images = HashMap::new();
        images.insert(
            "img.png".to_string(),
            PdfImageAsset::Rgba {
                pixels: vec![
                    40, 120, 200, 255, 60, 140, 220, 255, 80, 160, 240, 255, 100, 180, 255, 255,
                ],
                width: 2,
                height: 2,
            },
        );
        let opts = PdfExportOptions {
            images,
            ..Default::default()
        };
        let (bytes, summary) =
            export_markdown_to_pdf_bytes(&doc, &theme, &opts, &fonts).expect("dedup export");
        assert!(bytes.starts_with(b"%PDF-1.7"));
        assert_eq!(
            summary.link_count, 2,
            "both percent-encoded anchors must resolve"
        );
        assert_eq!(
            summary.image_count, 1,
            "same image referenced 3 times must reuse 1 PDF Image XObject"
        );
    }

    #[test]
    fn long_frontmatter_nested_containers_and_raw_html_paginate_cleanly() {
        let mut md = String::from(
            "---\nvery_long_custom_preserved_metadata_key_name: value-should-not-overlap\ntags: [a, b, c]\n---\n\n",
        );
        md.push_str("> [!note] 嵌套容器测试\n");
        for i in 0..35 {
            md.push_str(&format!(
                "> > 嵌套引用第 {i} 行，包含足够长度的文本以触发跨页切片并检验顶部留白与容器续接。\n>\n"
            ));
        }
        md.push_str("\n<div>\n");
        for i in 0..55 {
            md.push_str(&format!("  <p data-row=\"{i}\">Raw HTML line {i}</p>\n"));
        }
        md.push_str("</div>\n");

        let doc = MarkdownDocument::parse(&md);
        let theme = MarkdownTheme::light();
        let fonts = FontBook::system().expect("system fonts available");
        let opts = PdfExportOptions {
            page_size: PdfPageSize::A5,
            ..Default::default()
        };
        let (bytes, summary) =
            export_markdown_to_pdf_bytes(&doc, &theme, &opts, &fonts).expect("paginate export");
        assert!(bytes.starts_with(b"%PDF-1.7"));
        assert!(summary.page_count >= 2);
    }

    #[test]
    fn percent_decode_utf8_decodes_spaces_and_cjk() {
        assert_eq!(percent_decode_utf8("Section%20A%20B"), "Section A B");
        assert_eq!(
            percent_decode_utf8("%E4%B8%AD%E6%96%87%E6%A0%87%E9%A2%98"),
            "中文标题"
        );
        assert_eq!(percent_decode_utf8("plain-anchor%ZZ"), "plain-anchor%ZZ");
    }
}
