#![doc = include_str!("../README.md")]
mod canvas;
mod fonts;
mod images;
mod pdf_fonts;
mod subset;
mod svg;
mod writer;

pub use canvas::{Canvas, LineCap, LineJoin, PathCmd, StrokeStyle};
pub use fonts::{FontBook, Metrics, ShapedLine, TextSpan};

use images::PdfImage;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub enum PdfError {
    Io(io::Error),
    Invalid(String),
}
impl std::fmt::Display for PdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for PdfError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Invalid(_) => None,
        }
    }
}
impl From<io::Error> for PdfError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
pub type Result<T> = std::result::Result<T, PdfError>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
impl Rect {
    pub(crate) fn validate(self) -> Result<()> {
        if self.x.is_finite()
            && self.y.is_finite()
            && self.width >= 0.0
            && self.height >= 0.0
            && (self.x + self.width).is_finite()
            && (self.y + self.height).is_finite()
        {
            Ok(())
        } else {
            Err(PdfError::Invalid("invalid rectangle".into()))
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadii {
    pub tl: f32,
    pub tr: f32,
    pub br: f32,
    pub bl: f32,
}
impl CornerRadii {
    pub const fn all(radius: f32) -> Self {
        Self {
            tl: radius,
            tr: radius,
            br: radius,
            bl: radius,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}
impl Color {
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self::rgba(r, g, b, 1.0)
    }
    /// GPUI-style HSLA, all four components measured in the unit interval.
    pub fn hsla(h: f32, s: f32, l: f32, a: f32) -> Self {
        let channel = |n: f32| {
            let k = (n + h * 12.0).rem_euclid(12.0);
            l - s * l.min(1.0 - l) * ((k - 3.0).min(9.0 - k)).clamp(-1.0, 1.0)
        };
        Self::rgba(channel(0.0), channel(8.0), channel(4.0), a)
    }
    pub(crate) fn validate(self) -> Result<()> {
        if [self.r, self.g, self.b, self.a]
            .into_iter()
            .all(|v| (0.0..=1.0).contains(&v))
        {
            Ok(())
        } else {
            Err(PdfError::Invalid("invalid RGBA color".into()))
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct DocumentMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub creator: String,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PageId {
    document: u64,
    index: usize,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImageId {
    document: u64,
    index: usize,
}
#[derive(Clone, Debug)]
pub enum LinkTarget {
    Uri(String),
    PageDest { page: PageId, y_px: f32 },
}

struct Page {
    size: Size,
    canvas: Canvas,
    links: Vec<(Rect, LinkTarget)>,
}
struct Bookmark {
    title: String,
    level: u8,
    page: PageId,
    y_px: f32,
}
pub struct PdfDocument {
    id: u64,
    meta: DocumentMetadata,
    pages: Vec<Page>,
    images: Vec<PdfImage>,
    bookmarks: Vec<Bookmark>,
}
impl PdfDocument {
    pub fn new(meta: DocumentMetadata) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            meta,
            pages: Vec::new(),
            images: Vec::new(),
            bookmarks: Vec::new(),
        }
    }
    /// At the default PDF user unit, the portable upper bound is 14,400 points per side.
    pub fn add_page(&mut self, width_px: f32, height_px: f32) -> Result<PageId> {
        if ![width_px, height_px]
            .iter()
            .all(|&v| v > 0.0 && v <= 19200.0)
        {
            return Err(PdfError::Invalid(
                "page sides must be positive and at most 19,200 logical pixels".into(),
            ));
        }
        let id = PageId {
            document: self.id,
            index: self.pages.len(),
        };
        self.pages.push(Page {
            size: Size {
                width: width_px,
                height: height_px,
            },
            canvas: Canvas::default(),
            links: vec![],
        });
        Ok(id)
    }
    fn check_page(&self, page: PageId) -> Result<()> {
        if self.id == page.document && page.index < self.pages.len() {
            Ok(())
        } else {
            Err(PdfError::Invalid("page belongs to another document".into()))
        }
    }
    pub fn page_canvas(&mut self, page: PageId) -> Result<&mut Canvas> {
        self.check_page(page)?;
        Ok(&mut self.pages[page.index].canvas)
    }
    pub fn register_jpeg(&mut self, bytes: Vec<u8>, width: u32, height: u32) -> Result<ImageId> {
        let image = images::jpeg(bytes, width, height)?;
        Ok(self.add_image(image))
    }
    pub fn register_rgba(&mut self, rgba: Vec<u8>, width: u32, height: u32) -> Result<ImageId> {
        let image = images::rgba(rgba, width, height)?;
        Ok(self.add_image(image))
    }
    fn add_image(&mut self, image: PdfImage) -> ImageId {
        let id = ImageId {
            document: self.id,
            index: self.images.len(),
        };
        self.images.push(image);
        id
    }
    fn check_dest(&self, page: PageId, y: f32) -> Result<()> {
        self.check_page(page)?;
        if (0.0..=self.pages[page.index].size.height).contains(&y) {
            Ok(())
        } else {
            Err(PdfError::Invalid(
                "link destination lies outside its page".into(),
            ))
        }
    }
    pub fn add_link(&mut self, page: PageId, rect: Rect, target: LinkTarget) -> Result<()> {
        self.check_page(page)?;
        rect.validate()?;
        match &target {
            LinkTarget::PageDest { page, y_px } => self.check_dest(*page, *y_px)?,
            LinkTarget::Uri(uri) => {
                let valid_scheme = uri.split_once(':').is_some_and(|(scheme, tail)| {
                    if ["http", "https", "ftp"]
                        .iter()
                        .any(|s| scheme.eq_ignore_ascii_case(s))
                    {
                        tail.strip_prefix("//").is_some_and(|s| {
                            s.split(['/', '?', '#'])
                                .next()
                                .is_some_and(|host| !host.is_empty())
                        })
                    } else {
                        !tail.is_empty()
                            && (scheme.eq_ignore_ascii_case("mailto")
                                || scheme.eq_ignore_ascii_case("tel"))
                    }
                });
                if !valid_scheme || uri.chars().any(char::is_control) {
                    return Err(PdfError::Invalid(
                        "unsupported or malformed external URI".into(),
                    ));
                }
            }
        }
        self.pages[page.index].links.push((rect, target));
        Ok(())
    }
    pub fn add_outline(&mut self, title: String, level: u8, page: PageId, y_px: f32) -> Result<()> {
        self.check_dest(page, y_px)?;
        if !(1..=6).contains(&level) {
            return Err(PdfError::Invalid(
                "outline level must be 1 through 6".into(),
            ));
        }
        self.bookmarks.push(Bookmark {
            title,
            level,
            page,
            y_px,
        });
        Ok(())
    }
    /// Writes one PDF, including the cross-reference table, then flushes the destination.
    pub fn finish(self, font_book: &FontBook, out: impl Write) -> Result<()> {
        writer::finish(self, font_book, out)
    }
}

fn num(value: f32) -> String {
    if value == 0.0 {
        "0".into()
    } else {
        value.to_string()
    }
}
fn deflate(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(bytes)?;
    Ok(enc.finish()?)
}
