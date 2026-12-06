//! Windows PDF QA fixture. Run twice with distinct output paths and the same fonts.
//!
//! `cargo run --locked -p weftleaf-pdf --example validation -- OUTPUT.pdf`
//!
//! `python crates/weftleaf-pdf/tests/verify_pdf.py FIRST.pdf SECOND.pdf`

use std::{env, fs, io::BufWriter, path::PathBuf};
use weftleaf_pdf::{
    Canvas, Color, DocumentMetadata, FontBook, LinkTarget, PdfDocument, PdfError, Point, Rect,
    Result, TextSpan,
};

const CALIBRI: &str = "Calibri";
const CJK: &str = "Microsoft YaHei";
const CASCADIA: &str = "Cascadia Mono";
const WEIGHT_TEXT: &str = "Hamburgefontsiv 012345";
const EXTERNAL_URI: &str = "https://example.com/weftleaf-pdf";

// 3 × 2 baseline JPEG with a uniform green fill, encoded once for reproducibility.
const JPEG: &[u8] = b"\xff\xd8\xff\xe0\x00\x10\x4a\x46\x49\x46\x00\x01\x01\x00\x00\x01\
     \x00\x01\x00\x00\xff\xdb\x00\x43\x00\x02\x01\x01\x01\x01\x01\x02\
     \x01\x01\x01\x02\x02\x02\x02\x02\x04\x03\x02\x02\x02\x02\x05\x04\
     \x04\x03\x04\x06\x05\x06\x06\x06\x05\x06\x06\x06\x07\x09\x08\x06\
     \x07\x09\x07\x06\x06\x08\x0b\x08\x09\x0a\x0a\x0a\x0a\x0a\x06\x08\
     \x0b\x0c\x0b\x0a\x0c\x09\x0a\x0a\x0a\xff\xdb\x00\x43\x01\x02\x02\
     \x02\x02\x02\x02\x05\x03\x03\x05\x0a\x07\x06\x07\x0a\x0a\x0a\x0a\
     \x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\
     \x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\
     \x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\x0a\xff\xc0\
     \x00\x11\x08\x00\x02\x00\x03\x03\x01\x22\x00\x02\x11\x01\x03\x11\
     \x01\xff\xc4\x00\x15\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\
     \x00\x00\x00\x00\x00\x00\x00\x08\xff\xc4\x00\x14\x10\x01\x00\x00\
     \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xff\xc4\
     \x00\x15\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\
     \x00\x00\x00\x08\x09\xff\xc4\x00\x14\x11\x01\x00\x00\x00\x00\x00\
     \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xff\xda\x00\x0c\x03\
     \x01\x00\x02\x11\x03\x11\x00\x3f\x00\x9d\xc0\x0a\xd3\xcd\xff\xd9";

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let output = args.next().map(PathBuf::from);
    let output = output
        .filter(|_| args.next().is_none())
        .ok_or_else(|| PdfError::Invalid("usage: validation OUTPUT.pdf".into()))?;

    let font_dir = PathBuf::from(
        env::var_os("WINDIR").ok_or_else(|| PdfError::Invalid("WINDIR is not set".into()))?,
    )
    .join("Fonts");
    let mut fonts = FontBook::empty();
    for (filename, index) in [
        ("calibri.ttf", 0),
        ("msyhbd.ttc", 0),
        ("cambria.ttc", 1),
        ("CascadiaMono.ttf", 0),
    ] {
        let path = font_dir.join(filename);
        let bytes = fs::read(&path)
            .map_err(|error| PdfError::Invalid(format!("{}: {error}", path.display())))?;
        fonts.add_face(bytes, index).map_err(|error| {
            PdfError::Invalid(format!("{} face {index}: {error}", path.display()))
        })?;
    }

    let mut document = PdfDocument::new(DocumentMetadata {
        title: "Weftleaf PDF validation".into(),
        author: "Weftleaf".into(),
        ..Default::default()
    });
    let text_page = document.add_page(800.0, 1000.0)?;
    let icons_page = document.add_page(800.0, 1000.0)?;
    let rgba = document.register_rgba(vec![255, 0, 0, 0, 255, 0, 0, 128, 255, 0, 0, 255], 3, 1)?;
    let jpeg = document.register_jpeg(JPEG.to_vec(), 3, 2)?;

    let canvas = document.page_canvas(text_page)?;
    for (y, size, span) in [
        (65.0, 32.0, span("PDF validation", CALIBRI, 400)),
        (110.0, 28.0, span("中文粗体验证", CJK, 700)),
        (164.0, 30.0, span("𝐀𝑥 ℝ ∫", "Cambria Math", 400)),
        (220.0, 30.0, span("é e\u{0301} ffi q\u{0301}", CALIBRI, 400)),
        (282.0, 30.0, span(WEIGHT_TEXT, CASCADIA, 400)),
        (330.0, 30.0, span(WEIGHT_TEXT, CASCADIA, 700)),
        (560.0, 20.0, link_span("External link")),
        (605.0, 20.0, link_span("Go to icons")),
    ] {
        draw_text(canvas, &fonts, Point { x: 40.0, y }, size, span)?;
    }

    let rgba_rect = rect(40.0, 380.0, 120.0, 80.0);
    canvas.fill_rect(rgba_rect, Color::rgb(0.0, 0.0, 1.0))?;
    canvas.image(rgba, rgba_rect, 0.0)?;
    canvas.image(jpeg, rect(200.0, 380.0, 120.0, 80.0), 0.0)?;
    canvas.with_clip(rect(400.0, 380.0, 80.0, 60.0), |canvas| {
        canvas.fill_rect(
            rect(370.0, 360.0, 150.0, 110.0),
            Color::rgba(1.0, 0.0, 0.0, 0.5),
        )
    })?;
    canvas.fill_rect(rect(540.0, 380.0, 40.0, 80.0), Color::rgb(0.0, 1.0, 0.0))?;

    let canvas = document.page_canvas(icons_page)?;
    draw_text(
        canvas,
        &fonts,
        Point { x: 40.0, y: 65.0 },
        32.0,
        span("内置图标", CJK, 700),
    )?;
    draw_icons(canvas, &fonts)?;
    draw_text(
        canvas,
        &fonts,
        Point { x: 40.0, y: 872.0 },
        20.0,
        link_span("Back to text"),
    )?;

    document.add_link(
        text_page,
        rect(40.0, 540.0, 240.0, 30.0),
        LinkTarget::Uri(EXTERNAL_URI.into()),
    )?;
    document.add_link(
        text_page,
        rect(40.0, 585.0, 240.0, 30.0),
        LinkTarget::PageDest {
            page: icons_page,
            y_px: 80.0,
        },
    )?;
    document.add_link(
        icons_page,
        rect(40.0, 850.0, 180.0, 30.0),
        LinkTarget::PageDest {
            page: text_page,
            y_px: 110.0,
        },
    )?;
    document.add_outline("验证".into(), 1, text_page, 0.0)?;
    document.add_outline("内置图标".into(), 2, icons_page, 80.0)?;
    document.add_outline("最后一行".into(), 3, icons_page, 580.0)?;

    let pages = [text_page, icons_page];
    for (index, page) in pages.into_iter().enumerate() {
        let footer = format!("第{}页，共{}页", index + 1, pages.len());
        draw_text(
            document.page_canvas(page)?,
            &fonts,
            Point { x: 40.0, y: 960.0 },
            18.0,
            span(&footer, CJK, 700),
        )?;
    }

    document.finish(&fonts, BufWriter::new(fs::File::create(output)?))
}

fn span<'a>(text: &'a str, family: &'a str, weight: u16) -> TextSpan<'a> {
    TextSpan {
        text,
        family,
        fallbacks: &[],
        weight,
        italic: false,
        color: Color::rgb(0.0, 0.0, 0.0),
        background: None,
        underline: false,
        strikethrough: false,
    }
}

fn link_span(text: &str) -> TextSpan<'_> {
    TextSpan {
        color: Color::rgb(0.0, 0.2, 0.6),
        underline: true,
        ..span(text, CALIBRI, 400)
    }
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn draw_text(
    canvas: &mut Canvas,
    fonts: &FontBook,
    origin: Point,
    size: f32,
    span: TextSpan<'_>,
) -> Result<()> {
    canvas.text(origin, &fonts.shape_one(span, size)?)
}

fn draw_icons(canvas: &mut Canvas, fonts: &FontBook) -> Result<()> {
    let source = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../weftleaf-markdown/src/icons.rs"),
    )?;
    // shortcut: follows the source's single-line raw SVG literals until icons become assets.
    let icons: Vec<_> = source
        .lines()
        .filter_map(|line| {
            let (name, literal) = line
                .trim()
                .strip_prefix("Self::")?
                .split_once(" => br#\"")?;
            let svg = literal.strip_suffix("\"#,")?;
            (svg.starts_with("<svg ") && svg.ends_with("</svg>")).then_some((name, svg))
        })
        .collect();
    if icons.len() != 23 {
        return Err(PdfError::Invalid(format!(
            "expected 23 built-in icons, found {}",
            icons.len()
        )));
    }
    for (index, (name, svg)) in icons.into_iter().enumerate() {
        let x = 40.0 + (index % 6) as f32 * 120.0;
        let y = 100.0 + (index / 6) as f32 * 160.0;
        canvas.svg_icon(
            svg.as_bytes(),
            rect(x, y, 48.0, 48.0),
            Color::rgb(0.1, 0.2, 0.4),
        )?;
        draw_text(
            canvas,
            fonts,
            Point { x, y: y + 68.0 },
            14.0,
            span(name, CALIBRI, 400),
        )?;
    }
    Ok(())
}
