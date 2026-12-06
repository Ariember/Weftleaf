use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    sync::Arc,
};

use crate::{
    fonts::{FaceInstance, PlacedGlyph},
    subset,
    writer::{Alphas, Objects, unicode},
    *,
};

/// A character code may share its outline with another code with a different Unicode spelling.
struct EmbeddedFace {
    face: Arc<FaceInstance>,
    codes: HashMap<(u16, String), u16>,
    entries: Vec<(u16, String)>,
}
impl EmbeddedFace {
    fn code(&mut self, gid: u16, source: &str) -> Result<u16> {
        let key = (gid, source.to_owned());
        if let Some(cid) = self.codes.get(&key) {
            return Ok(*cid);
        }
        let cid = u16::try_from(self.entries.len() + 1)
            .map_err(|_| PdfError::Invalid("font exceeds 65,535 PDF character codes".into()))?;
        self.entries.push(key.clone());
        self.codes.insert(key, cid);
        Ok(cid)
    }
}

#[derive(Default)]
pub(crate) struct Fonts {
    indices: HashMap<usize, usize>,
    faces: Vec<EmbeddedFace>,
}

fn fill(out: &mut String, color: Color, alphas: &mut Alphas) {
    alphas.select(color.a, color.a, out);
    let _ = writeln!(out, "{} {} {} rg", num(color.r), num(color.g), num(color.b));
}
fn band(out: &mut String, r: Rect, color: Color, alphas: &mut Alphas) {
    fill(out, color, alphas);
    let _ = writeln!(
        out,
        "{} {} {} {} re f",
        num(r.x),
        num(r.y),
        num(r.width),
        num(r.height)
    );
}

fn decorations(out: &mut String, origin: Point, line: &ShapedLine, alphas: &mut Alphas) {
    let metrics = line.metrics();
    for glyph in line.glyphs.iter() {
        if !glyph.underline && !glyph.strikethrough && glyph.background.is_none() {
            continue;
        }
        let x = origin.x + glyph.pen_x;
        let y = origin.y;
        let thickness = (line.size_px * 0.055).max(0.5);
        if let Some(bg) = glyph.background {
            band(
                out,
                Rect {
                    x,
                    y: y - metrics.ascent,
                    width: glyph.advance,
                    height: metrics.ascent + metrics.descent,
                },
                bg,
                alphas,
            );
        }
        if glyph.underline {
            band(
                out,
                Rect {
                    x,
                    y: y + line.size_px * 0.09,
                    width: glyph.advance,
                    height: thickness,
                },
                glyph.color,
                alphas,
            );
        }
        if glyph.strikethrough {
            band(
                out,
                Rect {
                    x,
                    y: y - line.size_px * 0.28,
                    width: glyph.advance,
                    height: thickness,
                },
                glyph.color,
                alphas,
            );
        }
    }
}

impl Fonts {
    fn select(&mut self, glyph: &PlacedGlyph, source: &str) -> Result<(usize, u16)> {
        let identity = Arc::as_ptr(&glyph.face) as usize;
        let i = *self.indices.entry(identity).or_insert_with(|| {
            let i = self.faces.len();
            self.faces.push(EmbeddedFace {
                face: glyph.face.clone(),
                codes: HashMap::new(),
                entries: vec![],
            });
            i
        });
        Ok((i, self.faces[i].code(glyph.gid, source)?))
    }
    pub(crate) fn draw(
        &mut self,
        out: &mut String,
        origin: Point,
        line: &ShapedLine,
        alphas: &mut Alphas,
    ) -> Result<()> {
        if line.glyphs.is_empty() {
            return Ok(());
        }
        out.push_str("q\n");
        decorations(out, origin, line, alphas);
        let reordered = line
            .glyphs
            .windows(2)
            .any(|g| g[0].cluster.start > g[1].cluster.start);
        if reordered {
            let _ = writeln!(
                out,
                "/Span << /ActualText {} >> BDC",
                unicode(&line.text, true)
            );
        }
        out.push_str("BT\n");
        let mut chosen_font = None;
        let mut last_color = None;
        let mut last_bold = None;
        for cluster in line.glyphs.chunk_by(|a, b| a.cluster == b.cluster) {
            let text = &line.text[cluster[0].cluster.clone()];
            let multiple = cluster.len() > 1;
            if multiple && !reordered {
                let _ = writeln!(out, "/Span << /ActualText {} >> BDC", unicode(text, true));
            }
            let mut chars = text.chars();
            for (i, glyph) in cluster.iter().enumerate() {
                // Preserve all source scalars exactly once even in readers that ignore ActualText.
                let tail = chars.as_str();
                let source = if i + 1 == cluster.len() {
                    tail
                } else if let Some(ch) = chars.next() {
                    &tail[..ch.len_utf8()]
                } else {
                    ""
                };
                let (font, cid) = self.select(glyph, source)?;
                if chosen_font != Some(font) {
                    let _ = writeln!(out, "/F{font} {} Tf", num(line.size_px));
                    chosen_font = Some(font);
                }
                if last_color != Some(glyph.color) {
                    fill(out, glyph.color, alphas);
                    let c = glyph.color;
                    let _ = writeln!(out, "{} {} {} RG", num(c.r), num(c.g), num(c.b));
                    last_color = Some(c);
                }
                if last_bold != Some(glyph.face.synth_bold) {
                    if glyph.face.synth_bold {
                        let _ = writeln!(out, "{} w 2 Tr", num(line.size_px * 0.025));
                    } else {
                        out.push_str("0 Tr\n");
                    }
                    last_bold = Some(glyph.face.synth_bold);
                }
                let shear = if glyph.face.synth_italic {
                    "0.21256"
                } else {
                    "0"
                };
                let _ = writeln!(
                    out,
                    "1 0 {shear} -1 {} {} Tm <{cid:04X}> Tj",
                    num(origin.x + glyph.x),
                    num(origin.y + glyph.y)
                );
            }
            if multiple && !reordered {
                out.push_str("EMC\n");
            }
        }
        out.push_str("ET\n");
        if reordered {
            out.push_str("EMC\n");
        }
        out.push_str("Q\n");
        Ok(())
    }
    pub(crate) fn embed<W: Write>(self, objects: &mut Objects<W>) -> Result<String> {
        let mut resources = String::new();
        for (i, usage) in self.faces.into_iter().enumerate() {
            let wanted: BTreeSet<_> = usage.entries.iter().map(|(gid, _)| *gid).collect();
            let mut tag = [b'A'; 6];
            let mut sequence = i;
            for ch in tag.iter_mut().rev() {
                *ch += (sequence % 26) as u8;
                sequence /= 26;
            }
            let base = usage
                .face
                .name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(56)
                .collect::<String>();
            let name = format!(
                "{}+{}",
                String::from_utf8_lossy(&tag),
                if base.is_empty() {
                    "WeftLeafFont"
                } else {
                    &base
                }
            );
            let sf = subset::subset(&usage.face, &wanted, &name)?;
            let units = f32::from(sf.units);
            let scale = |n: i16| num(f32::from(n) * 1000. / units);
            let file = objects.stream(
                &format!("/Filter /FlateDecode /Length1 {}", sf.bytes.len()),
                &deflate(&sf.bytes)?,
            )?;
            let bbox = sf.bbox.map(scale).join(" ");
            let italic =
                usage.face.synth_italic || usage.face.name.to_lowercase().contains("italic");
            let desc=objects.add(&format!("<< /Type /FontDescriptor /FontName /{name} /Flags {} /FontBBox [{bbox}] /ItalicAngle {} /Ascent {} /Descent {} /CapHeight {} /StemV 80 /FontFile2 {file} 0 R >>",if italic{68}else{4},if italic{-12}else{0},scale(sf.ascent),scale(sf.descent),scale(sf.ascent)))?;
            let mut mapping = vec![0u8; 2];
            let mut widths = String::new();
            let mut cmap = String::from(
                "/CIDInit /ProcSet findresource begin\n12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /WeftLeaf-UCS def /CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
            );
            for (chunk_index, chunk) in usage.entries.chunks(100).enumerate() {
                let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
                for (offset, (gid, source)) in chunk.iter().enumerate() {
                    let cid = 1 + chunk_index * 100 + offset;
                    let mapped = sf
                        .gids
                        .get(gid)
                        .ok_or_else(|| PdfError::Invalid(format!("missing subset glyph {gid}")))?;
                    let width = sf
                        .widths
                        .get(gid)
                        .ok_or_else(|| PdfError::Invalid(format!("missing subset width {gid}")))?;
                    mapping.extend_from_slice(&mapped.to_be_bytes());
                    let _ = write!(widths, "{} ", num(f32::from(*width) * 1000. / units));
                    let _ = writeln!(cmap, "<{cid:04X}> {}", unicode(source, false));
                }
                cmap.push_str("endbfchar\n");
            }
            cmap.push_str("endcmap CMapName currentdict /CMap defineresource pop end end\n");
            let map = objects.stream("/Filter /FlateDecode", &deflate(&mapping)?)?;
            let unicode_map = objects.stream("/Filter /FlateDecode", &deflate(cmap.as_bytes())?)?;
            let cid=objects.add(&format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{name} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {desc} 0 R /CIDToGIDMap {map} 0 R /W [1 [{widths}]] >>"))?;
            let id=objects.add(&format!("<< /Type /Font /Subtype /Type0 /BaseFont /{name} /Encoding /Identity-H /DescendantFonts [{cid} 0 R] /ToUnicode {unicode_map} 0 R >>"))?;
            let _ = write!(resources, "/F{i} {id} 0 R ");
        }
        Ok(resources)
    }
}
