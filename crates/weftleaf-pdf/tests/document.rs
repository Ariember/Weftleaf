use std::io::{self, Write};
use weftleaf_pdf::*;

fn document() -> PdfDocument {
    PdfDocument::new(DocumentMetadata {
        title: "笺织 (PDF)".into(),
        ..Default::default()
    })
}

#[test]
fn handles_and_page_bounds_return_errors() -> Result<()> {
    let mut doc = document();
    assert!(doc.add_page(f32::NAN, 300.0).is_err());
    assert!(doc.add_page(1.0, 19201.0).is_err());
    assert!(doc.add_page(0.0, 100.0).is_err());
    let page = doc.add_page(816.0, 1056.0)?;
    let mut other = document();
    let foreign = other.add_page(100.0, 100.0)?;
    assert!(doc.page_canvas(foreign).is_err());
    assert!(doc.add_outline("O".into(), 7, page, 1.0).is_err());
    assert!(doc.add_outline("O".into(), 1, page, 1057.0).is_err());
    let rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 15.0,
        height: 14.0,
    };
    assert!(
        doc.add_link(
            page,
            rect,
            LinkTarget::PageDest {
                page: foreign,
                y_px: 1.0
            }
        )
        .is_err()
    );
    assert!(
        doc.add_link(page, rect, LinkTarget::Uri("javascript:alert(1)".into()))
            .is_err()
    );
    assert!(
        doc.add_link(page, rect, LinkTarget::Uri("https:///page".into()))
            .is_err()
    );
    let image = other.register_rgba(vec![255; 4], 1, 1)?;
    doc.page_canvas(page)?.image(image, rect, 0.0)?;
    assert!(doc.finish(&FontBook::empty(), io::sink()).is_err());
    Ok(())
}

#[test]
fn xref_points_to_every_object_and_links_use_page_space() -> Result<()> {
    let mut doc = document();
    let p1 = doc.add_page(816.0, 1056.0)?;
    let p2 = doc.add_page(400.0, 600.0)?;
    doc.add_outline("两页".into(), 2, p1, 0.0)?;
    doc.add_outline("跳级标题".into(), 5, p2, 40.0)?;
    doc.add_outline("同类".into(), 5, p2, 96.0)?;
    doc.add_outline("新章".into(), 1, p2, 96.0)?;
    let r = Rect {
        x: 8.0,
        y: 20.0,
        width: 16.0,
        height: 40.0,
    };
    doc.add_link(
        p1,
        r,
        LinkTarget::PageDest {
            page: p2,
            y_px: 96.0,
        },
    )?;
    doc.add_link(p1, r, LinkTarget::Uri("https://example.org/(笺)".into()))?;
    let mut pdf = vec![];
    doc.finish(&FontBook::empty(), &mut pdf)?;
    let source = String::from_utf8_lossy(&pdf);
    assert!(source.contains("/MediaBox [0 0 612 792]"));
    assert!(source.contains("/Rect [6 747 18 777]"));
    assert!(source.contains("/XYZ 0 378 null"));
    assert!(source.contains("/Count 4"));
    assert!(source.contains("/First ") && source.contains("/Prev ") && source.contains("/Next "));
    assert!(source.contains("/URI (https://example.org/\\(%E7%AC%BA\\))"));
    let start = source
        .rsplit_once("startxref\n")
        .and_then(|(_, s)| s.lines().next())
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| PdfError::Invalid("missing startxref".into()))?;
    let tail = std::str::from_utf8(&pdf[start..]).map_err(|e| PdfError::Invalid(e.to_string()))?;
    let mut lines = tail.lines();
    assert_eq!(lines.next(), Some("xref"));
    let count = lines
        .next()
        .and_then(|s| s.strip_prefix("0 "))
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| PdfError::Invalid("invalid xref size".into()))?;
    assert_eq!(lines.next(), Some("0000000000 65535 f"));
    for i in 1..count {
        let entry = lines
            .next()
            .ok_or_else(|| PdfError::Invalid("missing xref entry".into()))?;
        let offset = entry
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| PdfError::Invalid("invalid xref offset".into()))?;
        assert!(pdf[offset..].starts_with(format!("{i} 0 obj\n").as_bytes()));
    }
    Ok(())
}

struct FlushFailure;
impl Write for FlushFailure {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("destination failed"))
    }
}
#[test]
fn final_flush_failure_reaches_caller() -> Result<()> {
    let mut doc = document();
    doc.add_page(30.0, 30.0)?;
    assert!(matches!(
        doc.finish(&FontBook::empty(), FlushFailure),
        Err(PdfError::Io(_))
    ));
    Ok(())
}
#[test]
fn hsla_uses_normalized_hue_and_keeps_alpha() {
    assert_eq!(
        Color::hsla(0.0, 1.0, 0.5, 0.25),
        Color::rgba(1.0, 0.0, 0.0, 0.25)
    );
    assert_eq!(
        Color::hsla(0.5, 0.0, 0.25, 1.0),
        Color::rgb(0.25, 0.25, 0.25)
    );
}
