use std::{collections::HashMap, fmt::Write as _, io::Write};

use crate::{canvas::Op, pdf_fonts::Fonts, *};

/// Object numbers can be reserved for forward references. Object bodies go directly to the sink.
pub(crate) struct Objects<W> {
    out: W,
    offset: u64,
    offsets: Vec<Option<u64>>,
}
impl<W: Write> Objects<W> {
    fn new(out: W) -> Result<Self> {
        let mut objects = Self {
            out,
            offset: 0,
            offsets: vec![None],
        };
        objects.write(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(objects)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }
    pub(crate) fn reserve(&mut self) -> usize {
        let id = self.offsets.len();
        self.offsets.push(None);
        id
    }
    fn start(&mut self, id: usize) -> Result<()> {
        if self.offset > 9_999_999_999 {
            return Err(PdfError::Invalid(
                "PDF exceeds classic xref offset limit".into(),
            ));
        }
        self.offsets[id] = Some(self.offset);
        self.write(format!("{id} 0 obj\n").as_bytes())
    }
    pub(crate) fn put(&mut self, id: usize, body: &str) -> Result<()> {
        self.start(id)?;
        self.write(body.as_bytes())?;
        self.write(b"\nendobj\n")
    }
    pub(crate) fn add(&mut self, body: &str) -> Result<usize> {
        let id = self.reserve();
        self.put(id, body)?;
        Ok(id)
    }
    pub(crate) fn stream(&mut self, attrs: &str, data: &[u8]) -> Result<usize> {
        let id = self.reserve();
        self.start(id)?;
        self.write(format!("<< {attrs} /Length {} >>\nstream\n", data.len()).as_bytes())?;
        self.write(data)?;
        self.write(b"\nendstream\nendobj\n")?;
        Ok(id)
    }
    fn finish(mut self, catalog: usize, info: usize) -> Result<()> {
        let xref = self.offset;
        self.write(format!("xref\n0 {}\n0000000000 65535 f\r\n", self.offsets.len()).as_bytes())?;
        // Each classic xref entry is exactly 20 bytes including its line ending.
        for i in 1..self.offsets.len() {
            let offset =
                self.offsets[i].ok_or_else(|| PdfError::Invalid("unwritten PDF object".into()))?;
            self.write(format!("{offset:010} 00000 n\r\n").as_bytes())?;
        }
        self.write(format!("trailer\n<< /Size {} /Root {catalog} 0 R /Info {info} 0 R >>\nstartxref\n{xref}\n%%EOF\n",self.offsets.len()).as_bytes())?;
        self.out.flush()?;
        Ok(())
    }
}

pub(crate) fn unicode(s: &str, bom: bool) -> String {
    let mut out = String::from(if bom { "<FEFF" } else { "<" });
    for u in s.encode_utf16() {
        let _ = write!(out, "{u:04X}");
    }
    out.push('>');
    out
}
fn uri_string(uri: &str) -> String {
    let mut out = String::from("(");
    for &b in uri.as_bytes() {
        match b {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(b as char);
            }
            0x21..=0x7e => out.push(b as char),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out.push(')');
    out
}

#[derive(Default)]
pub(crate) struct Alphas {
    keys: HashMap<(u32, u32), usize>,
    values: Vec<(f32, f32)>,
}
impl Alphas {
    pub(crate) fn select(&mut self, fill: f32, stroke: f32, out: &mut String) {
        let id = *self
            .keys
            .entry((fill.to_bits(), stroke.to_bits()))
            .or_insert_with(|| {
                let id = self.values.len();
                self.values.push((fill, stroke));
                id
            });
        let _ = writeln!(out, "/G{id} gs");
    }
}

fn destination(page: PageId, y: f32, doc: &PdfDocument, pages: &[usize]) -> String {
    format!(
        "[{} 0 R /XYZ 0 {} null]",
        pages[page.index],
        num((doc.pages[page.index].size.height - y) * 0.75)
    )
}

#[derive(Default)]
struct OutlineNode {
    parent: usize,
    prev: Option<usize>,
    next: Option<usize>,
    first: Option<usize>,
    last: Option<usize>,
    descendants: usize,
}
fn outlines<W: Write>(
    doc: &PdfDocument,
    pages: &[usize],
    objects: &mut Objects<W>,
) -> Result<String> {
    if doc.bookmarks.is_empty() {
        return Ok(String::new());
    }
    let mut nodes = vec![OutlineNode::default()]; // synthetic root at level zero
    let mut stack = vec![(0u8, 0usize)];
    for item in &doc.bookmarks {
        while stack.last().is_some_and(|&(level, _)| level >= item.level) {
            stack.pop();
        }
        let parent = stack.last().map_or(0, |&(_, id)| id);
        let id = nodes.len();
        let prev = nodes[parent].last;
        if let Some(prev) = prev {
            nodes[prev].next = Some(id);
        }
        nodes[parent].first.get_or_insert(id);
        nodes[parent].last = Some(id);
        for &(_, ancestor) in &stack {
            nodes[ancestor].descendants += 1;
        }
        nodes.push(OutlineNode {
            parent,
            prev,
            ..OutlineNode::default()
        });
        stack.push((item.level, id));
    }
    let ids: Vec<_> = nodes.iter().map(|_| objects.reserve()).collect();
    for (i, node) in nodes.iter().enumerate() {
        let mut dict = String::from("<<");
        if i == 0 {
            dict.push_str("/Type /Outlines");
        } else {
            let item = &doc.bookmarks[i - 1];
            let _ = write!(
                dict,
                "/Parent {} 0 R /Title {} /Dest {}",
                ids[node.parent],
                unicode(&item.title, true),
                destination(item.page, item.y_px, doc, pages)
            );
        }
        for (key, id) in [
            ("Prev", node.prev),
            ("Next", node.next),
            ("First", node.first),
            ("Last", node.last),
        ] {
            if let Some(id) = id {
                let _ = write!(dict, " /{key} {} 0 R", ids[id]);
            }
        }
        if node.first.is_some() {
            let _ = write!(dict, " /Count {}", node.descendants);
        }
        dict.push_str(" >>");
        objects.put(ids[i], &dict)?;
    }
    Ok(format!("/Outlines {} 0 R", ids[0]))
}

fn image_matrix(rect: Rect, orientation: u8) -> String {
    let Rect {
        x,
        y,
        width: w,
        height: h,
    } = rect;
    // JPEG data starts in the top-left corner. The PDF image paints into a y-up unit square.
    let m = match orientation {
        2 => [-w, 0., 0., -h, x + w, y + h],
        3 => [-w, 0., 0., h, x + w, y],
        4 => [w, 0., 0., h, x, y],
        5 => [0., h, -w, 0., x + w, y],
        6 => [0., h, w, 0., x, y],
        7 => [0., -h, w, 0., x, y + h],
        8 => [0., -h, -w, 0., x + w, y + h],
        _ => [w, 0., 0., -h, x, y + h],
    };
    m.map(num).join(" ")
}

pub(crate) fn finish(doc: PdfDocument, book: &FontBook, out: impl Write) -> Result<()> {
    if doc.pages.is_empty() {
        return Err(PdfError::Invalid("a PDF requires at least one page".into()));
    }
    let mut objects = Objects::new(out)?;
    let catalog = objects.reserve();
    let tree = objects.reserve();
    let resources = objects.reserve();
    let pages: Vec<_> = doc.pages.iter().map(|_| objects.reserve()).collect();
    let mut fonts = Fonts::default();
    let mut alphas = Alphas::default();
    for (idx, page) in doc.pages.iter().enumerate() {
        let height = page.size.height * 0.75;
        let mut content = format!("q\n0.75 0 0 -0.75 0 {} cm\n", num(height));
        for op in &page.canvas.ops {
            match op {
                Op::Raw(raw) => {
                    content.push_str(raw);
                    content.push('\n');
                }
                Op::Alpha(fill, stroke) => alphas.select(*fill, *stroke, &mut content),
                Op::ActualText(s) => {
                    let _ = writeln!(content, "/Span << /ActualText {} >> BDC", unicode(s, true));
                }
                Op::Text(origin, line) => {
                    if !book.owns(line) {
                        return Err(PdfError::Invalid(
                            "line was shaped with another FontBook".into(),
                        ));
                    }
                    fonts.draw(&mut content, *origin, line, &mut alphas)?;
                }
                Op::Image(id, rect) => {
                    let im = doc
                        .images
                        .get(id.index)
                        .filter(|_| id.document == doc.id)
                        .ok_or_else(|| {
                            PdfError::Invalid("image belongs to another document".into())
                        })?;
                    let _ = writeln!(
                        content,
                        "q {} cm /I{} Do Q",
                        image_matrix(*rect, im.orientation),
                        id.index
                    );
                }
            }
        }
        content.push_str("Q\n");
        let stream = objects.stream("/Filter /FlateDecode", &deflate(content.as_bytes())?)?;
        let mut annots = String::new();
        for (r, target) in &page.links {
            let action = match target {
                LinkTarget::PageDest { page, y_px } => {
                    format!("/Dest {}", destination(*page, *y_px, &doc, &pages))
                }
                LinkTarget::Uri(s) => format!("/A << /S /URI /URI {} >>", uri_string(s)),
            };
            let bounds = [
                r.x * 0.75,
                height - (r.y + r.height) * 0.75,
                (r.x + r.width) * 0.75,
                height - r.y * 0.75,
            ]
            .map(num)
            .join(" ");
            let id = objects.add(&format!(
                "<< /Type /Annot /Subtype /Link /Rect [{bounds}] /Border [0 0 0] {action} >>"
            ))?;
            let _ = write!(annots, "{id} 0 R ");
        }
        objects.put(pages[idx],&format!("<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 {} {}] /Resources {resources} 0 R /Contents {stream} 0 R /Annots [{annots}] >>",num(page.size.width*0.75),num(height)))?;
    }
    let outline = outlines(&doc, &pages, &mut objects)?;
    let font_resources = fonts.embed(&mut objects)?;
    let mut graphics = String::new();
    for (i, (fill, stroke)) in alphas.values.into_iter().enumerate() {
        let id = objects.add(&format!(
            "<< /Type /ExtGState /ca {} /CA {} >>",
            num(fill),
            num(stroke)
        ))?;
        let _ = write!(graphics, "/G{i} {id} 0 R ");
    }
    let mut images = String::new();
    for (i, im) in doc.images.into_iter().enumerate() {
        let attrs = format!(
            "/Type /XObject /Subtype /Image /Width {} /Height {} /BitsPerComponent 8",
            im.width, im.height
        );
        let mut dict = format!(
            "{attrs} /ColorSpace /{} /Filter /{} {}",
            im.color_space, im.filter, im.extra
        );
        if let Some(alpha) = im.mask {
            let mask = objects.stream(
                &format!("{attrs} /ColorSpace /DeviceGray /Filter /FlateDecode"),
                &alpha,
            )?;
            let _ = write!(dict, " /SMask {mask} 0 R");
        }
        let id = objects.stream(&dict, &im.data)?;
        let _ = write!(images, "/I{i} {id} 0 R ");
    }
    objects.put(
        resources,
        &format!(
            "<< /Font << {font_resources} >> /ExtGState << {graphics} >> /XObject << {images} >> >>"
        ),
    )?;
    let kids: Vec<_> = pages.iter().map(|id| format!("{id} 0 R")).collect();
    objects.put(
        tree,
        &format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            kids.join(" ")
        ),
    )?;
    objects.put(
        catalog,
        &format!("<< /Type /Catalog /Pages {tree} 0 R {outline} >>"),
    )?;
    let meta = doc.meta;
    let info = objects.add(&format!(
        "<< /Title {} /Author {} /Subject {} /Creator {} /Producer (WeftLeaf) >>",
        unicode(&meta.title, true),
        unicode(&meta.author, true),
        unicode(&meta.subject, true),
        unicode(&meta.creator, true)
    ))?;
    objects.finish(catalog, info)
}
