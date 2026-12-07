use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use fontdb::{Database, Family, ID, Query, Source, Style, Weight};
use harfrust::{Direction, FontRef, Script, ShaperData, ShaperInstance, UnicodeBuffer, script};
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation;

use crate::{Color, PdfError, Rect, Result, subset::check_permissions};

/// A styled UTF-8 span. Font weights use the CSS range 100 through 900.
#[derive(Clone, Copy, Debug)]
pub struct TextSpan<'a> {
    pub text: &'a str,
    pub family: &'a str,
    pub fallbacks: &'a [&'a str],
    pub weight: u16,
    pub italic: bool,
    pub color: Color,
    pub background: Option<Color>,
    pub underline: bool,
    pub strikethrough: bool,
}

/// Horizontal advance and positive baseline distances, in 96 dpi logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
}

#[derive(Clone, Debug)]
pub struct ShapedLine {
    pub(crate) text: Arc<str>,
    pub(crate) size_px: f32,
    pub(crate) glyphs: Arc<Vec<PlacedGlyph>>,
    metrics: Metrics,
    owner: Arc<()>,
}

impl ShapedLine {
    pub fn metrics(&self) -> Metrics {
        self.metrics
    }

    /// Selection rectangles relative to the baseline, ordered from left to right.
    /// Partial grapheme or ligature selections include the entire shaped cluster.
    pub fn fragments(&self, source_bytes: Range<usize>) -> Result<Vec<Rect>> {
        if source_bytes.start > source_bytes.end
            || !self.text.is_char_boundary(source_bytes.start)
            || !self.text.is_char_boundary(source_bytes.end)
        {
            return Err(PdfError::Invalid("invalid UTF-8 selection range".into()));
        }
        if source_bytes.is_empty() {
            return Ok(Vec::new());
        }
        let mut intervals: Vec<_> = self
            .glyphs
            .iter()
            .filter(|glyph| {
                glyph.cluster.start < source_bytes.end && glyph.cluster.end > source_bytes.start
            })
            .map(|glyph| {
                let end = glyph.pen_x + glyph.advance;
                (glyph.pen_x.min(end), glyph.pen_x.max(end))
            })
            .collect();
        intervals.sort_by(|left, right| left.0.total_cmp(&right.0));
        let mut rectangles: Vec<Rect> = Vec::new();
        for (start, end) in intervals {
            if let Some(last) = rectangles.last_mut()
                && start <= last.x + last.width + 0.001
            {
                last.width = (last.x + last.width).max(end) - last.x;
                continue;
            }
            rectangles.push(Rect {
                x: start,
                y: -self.metrics.ascent,
                width: end - start,
                height: self.metrics.ascent + self.metrics.descent,
            });
        }
        Ok(rectangles)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PlacedGlyph {
    pub(crate) face: Arc<FaceInstance>,
    pub(crate) gid: u16,
    pub(crate) cluster: Range<usize>,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) advance: f32,
    pub(crate) color: Color,
    pub(crate) background: Option<Color>,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
    pub(crate) pen_x: f32,
}

pub(crate) struct FaceInstance {
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) index: u32,
    pub(crate) weight: u16,
    pub(crate) synth_bold: bool,
    pub(crate) synth_italic: bool,
    pub(crate) name: String,
    shaper_data: Arc<ShaperData>,
    shaper_instance: ShaperInstance,
    ascent: f32,
    descent: f32,
    units_per_em: f32,
}

impl fmt::Debug for FaceInstance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FaceInstance")
            .field("name", &self.name)
            .field("index", &self.index)
            .field("weight", &self.weight)
            .field("synth_bold", &self.synth_bold)
            .field("synth_italic", &self.synth_italic)
            .finish_non_exhaustive()
    }
}

struct LoadedFace {
    bytes: Arc<[u8]>,
    shaper_data: Arc<ShaperData>,
}

#[derive(Default)]
struct FontCache {
    files: HashMap<PathBuf, Arc<[u8]>>,
    faces: HashMap<ID, LoadedFace>,
    instances: HashMap<(ID, u16, bool), Arc<FaceInstance>>,
}

/// A font catalog with lazy, shared font data and stable instance identities.
pub struct FontBook {
    database: Database,
    cache: Mutex<FontCache>,
    owner: Arc<()>,
}

impl Default for FontBook {
    fn default() -> Self {
        Self::empty()
    }
}

impl FontBook {
    pub fn empty() -> Self {
        Self {
            database: Database::new(),
            cache: Mutex::new(FontCache::default()),
            owner: Arc::new(()),
        }
    }

    /// Index system and per-user fonts. Font bytes are retained only when used.
    pub fn system() -> Result<Self> {
        let mut book = Self::empty();
        book.database.load_system_fonts();
        #[cfg(target_os = "windows")]
        {
            // These variables also cover redirected Windows/user installations.
            for (variable, suffix) in [
                ("WINDIR", "Fonts"),
                ("LOCALAPPDATA", "Microsoft/Windows/Fonts"),
            ] {
                if let Some(root) = std::env::var_os(variable) {
                    let directory = PathBuf::from(root).join(suffix);
                    let indexed = book.database.faces().any(|face| {
                        matches!(&face.source, Source::File(path) if path.starts_with(&directory))
                    });
                    if !indexed {
                        book.database.load_fonts_dir(directory);
                    }
                }
            }
            book.database.set_serif_family("Times New Roman");
            book.database.set_sans_serif_family("Arial");
            book.database.set_monospace_family("Consolas");
        }
        if book.database.is_empty() {
            return Err(PdfError::Invalid("no system fonts found".into()));
        }
        Ok(book)
    }

    /// Register one face from a TTF, OTF or TTC, sharing the supplied allocation.
    pub fn add_face(&mut self, bytes: impl Into<Arc<[u8]>>, index: u32) -> Result<()> {
        let bytes = bytes.into();
        let face = parse_face(&bytes, index)?;
        check_permissions(&face)?;
        let font = FontRef::from_index(&bytes, index)
            .map_err(|error| PdfError::Invalid(format!("invalid shaping font: {error}")))?;
        let data = LoadedFace {
            shaper_data: Arc::new(ShaperData::new(&font)),
            bytes: bytes.clone(),
        };
        let mut source = Database::new();
        source.load_font_source(Source::Binary(Arc::new(bytes)));
        let info = source
            .faces()
            .find(|info| info.index == index)
            .cloned()
            .ok_or_else(|| PdfError::Invalid("font face has no usable family metadata".into()))?;
        let cache = self
            .cache
            .get_mut()
            .map_err(|_| PdfError::Invalid("font cache lock poisoned".into()))?;
        let id = self.database.push_face_info(info);
        cache.faces.insert(id, data);
        Ok(())
    }

    pub fn shape_one(&self, span: TextSpan<'_>, size_px: f32) -> Result<ShapedLine> {
        self.shape(&[span], size_px)
    }

    /// Shape a single horizontal line, applying bidi ordering across all spans.
    /// Graphemes crossing a span boundary use the style of their first character.
    pub fn shape(&self, spans: &[TextSpan<'_>], size_px: f32) -> Result<ShapedLine> {
        if !size_px.is_finite() || size_px <= 0.0 {
            return Err(PdfError::Invalid(
                "font size must be finite and positive".into(),
            ));
        }
        let mut text = String::new();
        let mut span_ends = Vec::with_capacity(spans.len());
        for span in spans {
            if !(100..=900).contains(&span.weight) {
                return Err(PdfError::Invalid("font weight must be in 100..=900".into()));
            }
            span.color.validate()?;
            if let Some(background) = span.background {
                background.validate()?;
            }
            text.push_str(span.text);
            span_ends.push(text.len());
        }
        if text.len() > u32::MAX as usize || text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
            return Err(PdfError::Invalid(
                "expected a single line of UTF-8 text".into(),
            ));
        }
        let text: Arc<str> = text.into();
        let mut line = ShapedLine {
            text: text.clone(),
            size_px,
            glyphs: Arc::default(),
            metrics: Metrics::default(),
            owner: self.owner.clone(),
        };
        if text.is_empty() {
            return Ok(line);
        }
        let candidates: Vec<_> = spans.iter().map(|span| self.candidates(span)).collect();
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| PdfError::Invalid("font cache lock poisoned".into()))?;
        let bidi = BidiInfo::new(&text, None);
        for paragraph in &bidi.paragraphs {
            let (levels, visual_runs) = bidi.visual_runs(paragraph, paragraph.range.clone());
            for visual_range in visual_runs {
                let rtl = levels[visual_range.start].is_rtl();
                let mut runs: Vec<ShapeRun> = Vec::new();
                for (offset, grapheme) in text[visual_range.clone()].grapheme_indices(true) {
                    let start = visual_range.start + offset;
                    let span_index = span_ends.partition_point(|end| *end <= start);
                    let span = &spans[span_index];
                    let face =
                        self.select_face(&mut cache, &candidates[span_index], span, grapheme)?;
                    let mut buffer = UnicodeBuffer::new();
                    buffer.push_str(grapheme);
                    buffer.guess_segment_properties();
                    runs.push(ShapeRun {
                        range: start..start + grapheme.len(),
                        span: span_index,
                        face,
                        script: buffer.script(),
                    });
                }
                // Common/inherited characters share the neighboring script context.
                let mut previous = script::UNKNOWN;
                for run in &mut runs {
                    if run.script == script::UNKNOWN {
                        run.script = previous;
                    }
                    previous = run.script;
                }
                let mut following = script::UNKNOWN;
                for run in runs.iter_mut().rev() {
                    if run.script == script::UNKNOWN {
                        run.script = following;
                    }
                    following = run.script;
                }
                let mut merged: Vec<ShapeRun> = Vec::new();
                for run in runs {
                    if let Some(last) = merged.last_mut()
                        && last.script == run.script
                        && Arc::ptr_eq(&last.face, &run.face)
                        && spans[last.span].color == spans[run.span].color
                        && spans[last.span].background == spans[run.span].background
                        && spans[last.span].underline == spans[run.span].underline
                        && spans[last.span].strikethrough == spans[run.span].strikethrough
                    {
                        last.range.end = run.range.end;
                    } else {
                        merged.push(run);
                    }
                }
                if rtl {
                    merged.reverse();
                }
                for run in merged {
                    shape_run(&mut line, &run, &spans[run.span], rtl)?;
                }
            }
        }
        if ![
            line.metrics.width,
            line.metrics.ascent,
            line.metrics.descent,
        ]
        .into_iter()
        .all(f32::is_finite)
            || line
                .glyphs
                .iter()
                .any(|glyph| !glyph.x.is_finite() || !glyph.y.is_finite())
        {
            return Err(PdfError::Invalid(
                "shaped line exceeds coordinate range".into(),
            ));
        }
        Ok(line)
    }

    pub(crate) fn owns(&self, line: &ShapedLine) -> bool {
        Arc::ptr_eq(&self.owner, &line.owner)
    }

    fn candidates(&self, span: &TextSpan<'_>) -> Vec<ID> {
        let mut candidates = Vec::new();
        for name in std::iter::once(span.family)
            .chain(span.fallbacks.iter().copied())
            .chain([
                "Segoe UI",
                "Microsoft YaHei UI",
                "Cambria Math",
                "Segoe UI Symbol",
                "Noto Sans",
                "Noto Sans CJK SC",
                "DejaVu Sans",
            ])
        {
            let family = match name {
                "serif" => Family::Serif,
                "sans-serif" => Family::SansSerif,
                "monospace" => Family::Monospace,
                _ => Family::Name(name),
            };
            if let Some(id) = self.database.query(&Query {
                families: &[family],
                weight: Weight(span.weight),
                style: if span.italic {
                    Style::Italic
                } else {
                    Style::Normal
                },
                ..Query::default()
            }) && !candidates.contains(&id)
            {
                candidates.push(id);
            }
        }
        candidates
    }

    fn select_face(
        &self,
        cache: &mut FontCache,
        candidates: &[ID],
        span: &TextSpan<'_>,
        grapheme: &str,
    ) -> Result<Arc<FaceInstance>> {
        let mut failure = None;
        for &id in candidates {
            let instance = match self.instance(cache, id, span.weight, span.italic) {
                Ok(instance) => instance,
                Err(error) => {
                    failure = Some(error);
                    continue;
                }
            };
            let face = parse_face(&instance.bytes, instance.index)?;
            let mut previous = None;
            let variations_supported = grapheme.chars().all(|character| {
                let supported = !variation_selector(character)
                    || previous.is_some_and(|base| {
                        face.glyph_variation_index(base, character)
                            .is_some_and(|glyph| glyph.0 != 0)
                    });
                previous = Some(character);
                supported
            });
            if !variations_supported {
                continue;
            }
            let font = FontRef::from_index(&instance.bytes, instance.index)
                .map_err(|error| PdfError::Invalid(format!("invalid shaping font: {error}")))?;
            let shaper = instance
                .shaper_data
                .shaper(&font)
                .instance(Some(&instance.shaper_instance))
                .build();
            let mut buffer = UnicodeBuffer::new();
            buffer.push_str(grapheme);
            buffer.guess_segment_properties();
            let shaped = shaper.shape(buffer, Default::default());
            // Probe the shaper's chosen cmap and normalization, including combining marks.
            if shaped.glyph_infos().iter().all(|glyph| glyph.glyph_id != 0)
                || grapheme.chars().all(default_ignorable)
            {
                return Ok(instance);
            }
        }
        let detail = failure
            .map(|error| format!(" ({error})"))
            .unwrap_or_default();
        Err(PdfError::Invalid(format!(
            "no embeddable font covers grapheme {grapheme:?}{detail}"
        )))
    }

    fn instance(
        &self,
        cache: &mut FontCache,
        id: ID,
        weight: u16,
        italic: bool,
    ) -> Result<Arc<FaceInstance>> {
        let key = (id, weight, italic);
        if let Some(instance) = cache.instances.get(&key) {
            return Ok(instance.clone());
        }
        let info = self
            .database
            .face(id)
            .ok_or_else(|| PdfError::Invalid("unknown font face".into()))?;
        if let std::collections::hash_map::Entry::Vacant(entry) = cache.faces.entry(id) {
            let bytes = match &info.source {
                Source::Binary(data) => Arc::from(data.as_ref().as_ref()),
                Source::File(path) => match cache.files.get(path) {
                    Some(bytes) => bytes.clone(),
                    None => {
                        let bytes: Arc<[u8]> = std::fs::read(path)?.into();
                        cache.files.insert(path.clone(), bytes.clone());
                        bytes
                    }
                },
                #[allow(unreachable_patterns)]
                _ => self
                    .database
                    .with_face_data(id, |data, _| Arc::<[u8]>::from(data))
                    .ok_or_else(|| PdfError::Invalid("failed to read font face data".into()))?,
            };
            check_permissions(&parse_face(&bytes, info.index)?)?;
            let font = FontRef::from_index(&bytes, info.index)
                .map_err(|error| PdfError::Invalid(format!("invalid shaping font: {error}")))?;
            entry.insert(LoadedFace {
                shaper_data: Arc::new(ShaperData::new(&font)),
                bytes,
            });
        }
        let loaded = &cache.faces[&id];
        let mut face = parse_face(&loaded.bytes, info.index)?;
        let weight_axis = face
            .variation_axes()
            .into_iter()
            .find(|axis| axis.tag == ttf_parser::Tag::from_bytes(b"wght"));
        let effective_weight = weight_axis.map_or(f32::from(info.weight.0), |axis| {
            f32::from(weight).clamp(axis.min_value, axis.max_value)
        });
        face.set_variation(ttf_parser::Tag::from_bytes(b"wght"), f32::from(weight));
        let font = FontRef::from_index(&loaded.bytes, info.index)
            .map_err(|error| PdfError::Invalid(format!("invalid shaping font: {error}")))?;
        let instance = Arc::new(FaceInstance {
            bytes: loaded.bytes.clone(),
            index: info.index,
            weight,
            synth_bold: weight >= 600 && effective_weight < 600.0,
            synth_italic: italic && info.style == Style::Normal,
            name: info.post_script_name.clone(),
            shaper_data: loaded.shaper_data.clone(),
            shaper_instance: ShaperInstance::from_variations(
                &font,
                [(harfrust::Tag::new(b"wght"), f32::from(weight))],
            ),
            ascent: f32::from(face.ascender()).max(0.0),
            descent: (-f32::from(face.descender())).max(0.0),
            units_per_em: f32::from(face.units_per_em()),
        });
        cache.instances.insert(key, instance.clone());
        Ok(instance)
    }
}

struct ShapeRun {
    range: Range<usize>,
    span: usize,
    face: Arc<FaceInstance>,
    script: Script,
}

fn shape_run(line: &mut ShapedLine, run: &ShapeRun, span: &TextSpan<'_>, rtl: bool) -> Result<()> {
    let face = &run.face;
    let font = FontRef::from_index(&face.bytes, face.index)
        .map_err(|error| PdfError::Invalid(format!("invalid shaping font: {error}")))?;
    let shaper = face
        .shaper_data
        .shaper(&font)
        .instance(Some(&face.shaper_instance))
        .build();
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(&line.text[run.range.clone()]);
    buffer.set_pre_context(&line.text[..run.range.start]);
    buffer.set_post_context(&line.text[run.range.end..]);
    buffer.set_direction(if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    });
    buffer.set_script(run.script);
    let output = shaper.shape(buffer, Default::default());
    let mut boundaries: Vec<_> = output
        .glyph_infos()
        .iter()
        .map(|info| info.cluster as usize)
        .collect();
    boundaries.push(run.range.len());
    boundaries.sort_unstable();
    boundaries.dedup();
    let scale = line.size_px / face.units_per_em;
    line.metrics.ascent = line.metrics.ascent.max(face.ascent * scale);
    line.metrics.descent = line.metrics.descent.max(face.descent * scale);
    let glyphs = Arc::make_mut(&mut line.glyphs);
    for (info, position) in output.glyph_infos().iter().zip(output.glyph_positions()) {
        let start = info.cluster as usize;
        let end = boundaries[boundaries.partition_point(|boundary| *boundary <= start)];
        if info.glyph_id == 0
            && !line.text[run.range.start + start..run.range.start + end]
                .chars()
                .all(default_ignorable)
        {
            return Err(PdfError::Invalid(format!(
                "font {} produced a missing glyph",
                face.name
            )));
        }
        let advance = position.x_advance as f32 * scale;
        glyphs.push(PlacedGlyph {
            face: face.clone(),
            gid: info.glyph_id as u16,
            cluster: run.range.start + start..run.range.start + end,
            x: line.metrics.width + position.x_offset as f32 * scale,
            y: -(position.y_offset as f32) * scale,
            advance,
            color: span.color,
            background: span.background,
            underline: span.underline,
            strikethrough: span.strikethrough,
            pen_x: line.metrics.width,
        });
        line.metrics.width += advance;
    }
    Ok(())
}

fn parse_face(bytes: &[u8], index: u32) -> Result<ttf_parser::Face<'_>> {
    ttf_parser::Face::parse(bytes, index)
        .map_err(|error| PdfError::Invalid(format!("invalid font face {index}: {error}")))
}

fn default_ignorable(character: char) -> bool {
    matches!(character,
        '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}'..='\u{1160}'
        | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}'
        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e0fff}')
}

fn variation_selector(character: char) -> bool {
    matches!(character, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str) -> TextSpan<'_> {
        TextSpan {
            text,
            family: "Cambria",
            fallbacks: &[],
            weight: 400,
            italic: false,
            color: Color::rgb(0.0, 0.0, 0.0),
            background: None,
            underline: false,
            strikethrough: false,
        }
    }

    #[test]
    fn validates_inputs_and_empty_line_ownership() -> Result<()> {
        let book = FontBook::empty();
        let other = FontBook::empty();
        let line = book.shape_one(span(""), 16.0)?;
        assert_eq!(line.metrics(), Metrics::default());
        assert!(book.owns(&line));
        assert!(book.owns(&line.clone()));
        assert!(!other.owns(&line));
        assert!(line.fragments(0..0)?.is_empty());
        assert!(line.fragments(0..1).is_err());
        assert!(book.shape_one(span("a"), 16.0).is_err());
        assert!(book.shape_one(span("\n"), 16.0).is_err());
        for size in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(book.shape_one(span(""), size).is_err());
        }
        assert!(
            book.shape_one(
                TextSpan {
                    weight: 99,
                    ..span("")
                },
                16.0
            )
            .is_err()
        );
        assert!(
            book.shape_one(
                TextSpan {
                    color: Color::rgba(0.0, 0.0, f32::NAN, 1.0),
                    ..span("")
                },
                16.0
            )
            .is_err()
        );
        assert!(
            FontBook::empty()
                .add_face(Vec::from(&b"invalid font"[..]), 0)
                .is_err()
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn font_bytes(name: &str) -> Result<Arc<[u8]>> {
        let root = std::env::var_os("WINDIR")
            .ok_or_else(|| PdfError::Invalid("WINDIR is unavailable".into()))?;
        Ok(std::fs::read(PathBuf::from(root).join("Fonts").join(name))?.into())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn collection_faces_share_bytes_and_instances() -> Result<()> {
        let bytes = font_bytes("cambria.ttc")?;
        let mut book = FontBook::empty();
        book.add_face(bytes.clone(), 0)?;
        book.add_face(bytes.clone(), 1)?;
        assert!(book.add_face(bytes.clone(), u32::MAX).is_err());
        let first = book.shape_one(span("Cambria"), 20.0)?;
        let second = book.shape_one(span("Cambria"), 30.0)?;
        assert_eq!(first.glyphs[0].face.index, 0);
        assert!(Arc::ptr_eq(&first.glyphs[0].face, &second.glyphs[0].face));
        assert!(Arc::ptr_eq(&bytes, &first.glyphs[0].face.bytes));
        let math = book.shape_one(
            TextSpan {
                family: "Cambria Math",
                ..span("𝐀𝑥")
            },
            20.0,
        )?;
        assert!(
            math.glyphs
                .iter()
                .all(|glyph| glyph.gid != 0 && glyph.face.index == 1)
        );
        assert!(Arc::ptr_eq(&bytes, &math.glyphs[0].face.bytes));
        assert!(format!("{:?}", first.glyphs[0].face).len() < 256);
        assert!((second.metrics().width / first.metrics().width - 1.5).abs() < 0.001);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn variable_weight_and_synthetic_styles() -> Result<()> {
        let mut book = FontBook::empty();
        book.add_face(font_bytes("CascadiaMono.ttf")?, 0)?;
        let normal = book.shape_one(
            TextSpan {
                family: "Cascadia Mono",
                ..span("A")
            },
            16.0,
        )?;
        let bold = book.shape_one(
            TextSpan {
                family: "Cascadia Mono",
                weight: 700,
                italic: true,
                ..span("A")
            },
            16.0,
        )?;
        assert!(!Arc::ptr_eq(&normal.glyphs[0].face, &bold.glyphs[0].face));
        assert!(Arc::ptr_eq(
            &normal.glyphs[0].face.bytes,
            &bold.glyphs[0].face.bytes
        ));
        assert_eq!(bold.glyphs[0].face.weight, 700);
        assert!(!bold.glyphs[0].face.synth_bold);
        assert!(bold.glyphs[0].face.synth_italic);
        assert_ne!(
            normal.glyphs[0].face.shaper_instance.coords(),
            bold.glyphs[0].face.shaper_instance.coords()
        );

        let mut static_book = FontBook::empty();
        static_book.add_face(font_bytes("arial.ttf")?, 0)?;
        let synthetic = static_book.shape_one(
            TextSpan {
                family: "Arial",
                weight: 700,
                italic: true,
                ..span("A")
            },
            16.0,
        )?;
        assert!(synthetic.glyphs[0].face.synth_bold);
        assert!(synthetic.glyphs[0].face.synth_italic);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn fallback_ligatures_and_cluster_selections() -> Result<()> {
        let mut book = FontBook::empty();
        book.add_face(font_bytes("CascadiaMono.ttf")?, 0)?;
        book.add_face(font_bytes("cambria.ttc")?, 1)?;
        book.add_face(font_bytes("arial.ttf")?, 0)?;
        book.add_face(font_bytes("calibri.ttf")?, 0)?;
        let line = book.shape_one(
            TextSpan {
                family: "Cascadia Mono",
                fallbacks: &["Cambria Math", "Arial"],
                ..span("A 𝐀𝑥 e\u{301} ffi א\u{5b7}")
            },
            18.0,
        )?;
        assert!(line.glyphs.iter().all(|glyph| glyph.gid != 0));
        assert!(
            line.glyphs
                .iter()
                .any(|glyph| glyph.face.name.contains("CambriaMath"))
        );
        for glyph in line.glyphs.iter() {
            assert!(line.text.is_char_boundary(glyph.cluster.start));
            assert!(line.text.is_char_boundary(glyph.cluster.end));
        }
        let accent = line
            .text
            .find('\u{301}')
            .ok_or_else(|| PdfError::Invalid("missing test accent".into()))?;
        assert_eq!(
            line.fragments(accent..accent + 2)?,
            line.fragments(accent - 1..accent + 2)?
        );
        assert!(line.fragments(accent + 1..accent + 2).is_err());

        let ligature = book.shape_one(
            TextSpan {
                family: "Calibri",
                ..span("ffi")
            },
            18.0,
        )?;
        assert_eq!(ligature.glyphs.len(), 1);
        assert_eq!(ligature.glyphs[0].cluster, 0..3);
        assert_eq!(ligature.fragments(0..1)?, ligature.fragments(0..3)?);
        let split = book.shape(
            &[
                TextSpan {
                    family: "Calibri",
                    ..span("f")
                },
                TextSpan {
                    family: "Calibri",
                    ..span("fi")
                },
            ],
            18.0,
        )?;
        assert_eq!(split.glyphs.len(), 1);
        assert_eq!(split.glyphs[0].cluster, 0..3);
        assert_eq!(split.metrics(), ligature.metrics());
        assert!(book.shape_one(span("\u{10ffff}"), 18.0).is_err());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn bidi_reorders_across_spans_and_preserves_styles() -> Result<()> {
        let mut book = FontBook::empty();
        book.add_face(font_bytes("arial.ttf")?, 0)?;
        let red = Color::rgb(1.0, 0.0, 0.0);
        let spans = [
            TextSpan {
                family: "Arial",
                ..span("abc ")
            },
            TextSpan {
                family: "Arial",
                color: red,
                background: Some(red),
                underline: true,
                strikethrough: true,
                ..span("אבג 123")
            },
            TextSpan {
                family: "Arial",
                ..span(" xyz")
            },
        ];
        let line = book.shape(&spans, 16.0)?;
        let hebrew: Vec<_> = line
            .glyphs
            .iter()
            .filter(|glyph| (4..10).contains(&glyph.cluster.start))
            .collect();
        assert_eq!(
            hebrew
                .iter()
                .map(|glyph| glyph.cluster.start)
                .collect::<Vec<_>>(),
            [8, 6, 4]
        );
        assert!(hebrew.iter().all(|glyph| glyph.color == red
            && glyph.background == Some(red)
            && glyph.underline
            && glyph.strikethrough));
        assert_eq!(line.fragments(0..6)?.len(), 2);
        assert_eq!(line.fragments(0..line.text.len())?.len(), 1);
        assert!(line.glyphs.iter().all(|glyph| glyph.y.is_finite()));
        let arabic = book.shape_one(
            TextSpan {
                family: "Arial",
                ..span("سلام")
            },
            16.0,
        )?;
        assert!(arabic.glyphs.len() < 4);
        assert!(
            arabic
                .glyphs
                .iter()
                .all(|glyph| glyph.advance >= 0.0 && glyph.gid != 0)
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn rejects_embedding_restrictions() -> Result<()> {
        let original = font_bytes("arial.ttf")?;
        let face = parse_face(&original, 0)?;
        let offset = face
            .raw_face()
            .table_records
            .into_iter()
            .find(|record| record.tag == ttf_parser::Tag::from_bytes(b"OS/2"))
            .ok_or_else(|| PdfError::Invalid("test font has no OS/2 table".into()))?
            .offset as usize;
        for permissions in [0x0002_u16, 0x0100, 0x0200, 0x000c] {
            let mut bytes = original.to_vec();
            bytes[offset..offset + 2].copy_from_slice(&4_u16.to_be_bytes());
            bytes[offset + 8..offset + 10].copy_from_slice(&permissions.to_be_bytes());
            assert!(FontBook::empty().add_face(bytes, 0).is_err());
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn unsupported_characters_only_load_the_configured_fallbacks() -> Result<()> {
        let book = FontBook::system()?;
        let input = TextSpan {
            family: "Arial",
            ..span("\u{10ffff}")
        };
        let candidates = book.candidates(&input);
        assert!(book.database.len() > candidates.len());
        assert!(book.shape_one(input, 16.0).is_err());
        let cache = book
            .cache
            .lock()
            .map_err(|_| PdfError::Invalid("font cache lock poisoned".into()))?;
        assert!(cache.faces.keys().all(|id| candidates.contains(id)));
        assert!(cache.instances.len() <= candidates.len());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn unsupported_variation_selectors_require_an_explicit_mapping() -> Result<()> {
        let mut book = FontBook::empty();
        book.add_face(font_bytes("seguisym.ttf")?, 0)?;
        let input = TextSpan {
            family: "Segoe UI Symbol",
            ..span("\u{2764}")
        };
        assert!(book.shape_one(input, 16.0).is_ok());
        assert!(
            book.shape_one(
                TextSpan {
                    text: "\u{2764}\u{fe0f}",
                    ..input
                },
                16.0
            )
            .is_err()
        );
        assert!(
            book.shape_one(
                TextSpan {
                    text: "A\u{e0100}",
                    ..input
                },
                16.0
            )
            .is_err()
        );
        assert!(
            book.shape_one(
                TextSpan {
                    text: "\u{fe0f}",
                    ..input
                },
                16.0
            )
            .is_err()
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn inject_ucs4_format12_notdef_for_a(bytes: &mut Vec<u8>) -> Result<()> {
        let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
        let mut cmap_dir_idx = None;
        for idx in 0..num_tables {
            let entry = 12 + idx * 16;
            if &bytes[entry..entry + 4] == b"cmap" {
                cmap_dir_idx = Some(entry);
                break;
            }
        }
        let cmap_dir =
            cmap_dir_idx.ok_or_else(|| PdfError::Invalid("test font has no cmap".into()))?;
        let cmap_offset = u32::from_be_bytes([
            bytes[cmap_dir + 8],
            bytes[cmap_dir + 9],
            bytes[cmap_dir + 10],
            bytes[cmap_dir + 11],
        ]) as usize;
        let cmap_len = u32::from_be_bytes([
            bytes[cmap_dir + 12],
            bytes[cmap_dir + 13],
            bytes[cmap_dir + 14],
            bytes[cmap_dir + 15],
        ]) as usize;

        let orig_cmap = bytes[cmap_offset..cmap_offset + cmap_len].to_vec();
        let orig_count = u16::from_be_bytes([orig_cmap[2], orig_cmap[3]]) as usize;
        let kept_records: Vec<([u8; 4], u32)> = orig_cmap[4..4 + orig_count * 8]
            .as_chunks::<8>()
            .0
            .iter()
            .filter(|r| r[..4] != [0, 3, 0, 10])
            .map(|r| {
                (
                    [r[0], r[1], r[2], r[3]],
                    u32::from_be_bytes([r[4], r[5], r[6], r[7]]),
                )
            })
            .collect();
        let new_count = kept_records.len() + 1;
        let orig_header_len = 4 + orig_count * 8;
        let new_header_len = 4 + new_count * 8;
        let subtables = &orig_cmap[orig_header_len..];

        let mut records: Vec<([u8; 4], u32)> = kept_records
            .into_iter()
            .map(|(key, off)| {
                let rel = (off as usize)
                    .checked_sub(orig_header_len)
                    .expect("subtable offset after cmap header");
                (key, (new_header_len + rel) as u32)
            })
            .collect();

        let raw_subtable_offset = (new_header_len + subtables.len()) as u32;
        let pad = ((4 - (raw_subtable_offset % 4)) % 4) as usize;
        let aligned_subtable_offset = raw_subtable_offset + pad as u32;
        records.push(([0, 3, 0, 10], aligned_subtable_offset));
        records.sort_by_key(|(key, _)| *key);

        let mut new_cmap = Vec::with_capacity(new_header_len + subtables.len() + pad + 28);
        new_cmap.extend_from_slice(&orig_cmap[0..2]); // version
        new_cmap.extend_from_slice(&(new_count as u16).to_be_bytes());
        for (key, off) in records {
            new_cmap.extend_from_slice(&key);
            new_cmap.extend_from_slice(&off.to_be_bytes());
        }
        new_cmap.extend_from_slice(subtables);
        new_cmap.resize(new_cmap.len() + pad, 0);

        // Format 12 UCS-4 subtable (28 bytes): maps 'A'..'A' -> glyph 0 (.notdef).
        new_cmap.extend_from_slice(&12_u16.to_be_bytes());
        new_cmap.extend_from_slice(&0_u16.to_be_bytes());
        new_cmap.extend_from_slice(&28_u32.to_be_bytes());
        new_cmap.extend_from_slice(&0_u32.to_be_bytes());
        new_cmap.extend_from_slice(&1_u32.to_be_bytes());
        new_cmap.extend_from_slice(&u32::from('A').to_be_bytes());
        new_cmap.extend_from_slice(&u32::from('A').to_be_bytes());
        new_cmap.extend_from_slice(&0_u32.to_be_bytes());

        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        let new_cmap_offset = bytes.len() as u32;
        let new_cmap_len = new_cmap.len() as u32;
        bytes.extend_from_slice(&new_cmap);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }

        bytes[cmap_dir + 8..cmap_dir + 12].copy_from_slice(&new_cmap_offset.to_be_bytes());
        bytes[cmap_dir + 12..cmap_dir + 16].copy_from_slice(&new_cmap_len.to_be_bytes());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn fallback_probes_the_cmap_chosen_by_the_shaper() -> Result<()> {
        let mut bytes = font_bytes("arial.ttf")?.to_vec();
        inject_ucs4_format12_notdef_for_a(&mut bytes)?;
        assert!(
            parse_face(&bytes, 0)?
                .glyph_index('A')
                .is_some_and(|glyph| glyph.0 != 0)
        );
        let mut book = FontBook::empty();
        book.add_face(bytes, 0)?;
        book.add_face(font_bytes("calibri.ttf")?, 0)?;
        let line = book.shape_one(
            TextSpan {
                family: "Arial",
                fallbacks: &["Calibri"],
                ..span("A")
            },
            16.0,
        )?;
        assert_eq!(line.glyphs.len(), 1);
        assert!(line.glyphs[0].face.name.starts_with("Calibri"));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn system_families_and_mixed_text() -> Result<()> {
        let book = FontBook::system()?;
        let line = book.shape_one(
            TextSpan {
                family: "Microsoft YaHei UI",
                weight: 700,
                ..span("中文粗体 𝐀𝑥 e\u{301} ffi")
            },
            18.0,
        )?;
        assert!(line.metrics().width > 0.0);
        assert!(line.metrics().ascent > 0.0);
        assert!(line.glyphs.iter().all(|glyph| glyph.gid != 0));
        assert!(book.owns(&line));
        assert!(!FontBook::empty().owns(&line));
        let ui = self::span("文");
        let ui = book.shape_one(
            TextSpan {
                family: "Microsoft YaHei UI",
                ..ui
            },
            16.0,
        )?;
        let normal = book.shape_one(
            TextSpan {
                family: "Microsoft YaHei",
                ..span("文")
            },
            16.0,
        )?;
        assert_ne!(ui.glyphs[0].face.index, normal.glyphs[0].face.index);
        assert!(Arc::ptr_eq(
            &ui.glyphs[0].face.bytes,
            &normal.glyphs[0].face.bytes
        ));
        Ok(())
    }
}
