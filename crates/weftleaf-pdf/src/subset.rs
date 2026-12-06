use std::collections::{BTreeMap, BTreeSet};

use skrifa::{MetadataProvider, instance::NormalizedCoord, outline::DrawSettings};
use ttf_parser::{Face, GlyphId, OutlineBuilder, Tag};

use crate::{PdfError, Result, fonts::FaceInstance};

pub(crate) struct Subset {
    pub(crate) bytes: Vec<u8>,
    pub(crate) gids: BTreeMap<u16, u16>,
    pub(crate) widths: BTreeMap<u16, u16>,
    pub(crate) units: u16,
    pub(crate) bbox: [i16; 4],
    pub(crate) ascent: i16,
    pub(crate) descent: i16,
}

pub(crate) fn subset(
    instance: &FaceInstance,
    requested: &BTreeSet<u16>,
    postscript_name: &str,
) -> Result<Subset> {
    if postscript_name.is_empty()
        || postscript_name.len() > 63
        || !postscript_name
            .bytes()
            .all(|byte| (33..=126).contains(&byte) && !b"[](){}<>/%".contains(&byte))
    {
        return Err(invalid("Invalid subset PostScript name"));
    }
    let mut face = Face::parse(&instance.bytes, instance.index)
        .map_err(|error| invalid(format!("Invalid font {}: {error:?}", instance.name)))?;
    check_permissions(&face)?;
    let tables = face.tables();
    for (tag, valid) in [
        (*b"fvar", tables.fvar.is_some()),
        (*b"gvar", tables.gvar.is_some()),
        (*b"avar", tables.avar.is_some()),
        (*b"HVAR", tables.hvar.is_some()),
        (*b"MVAR", tables.mvar.is_some()),
        (*b"CFF ", tables.cff.is_some()),
        (*b"CFF2", tables.cff2.is_some()),
        (*b"VARC", false),
    ] {
        if !valid
            && face
                .raw_face()
                .table_records
                .into_iter()
                .any(|record| record.tag == Tag::from_bytes(&tag))
        {
            return Err(invalid(format!(
                "Invalid or unsupported {} font table",
                String::from_utf8_lossy(&tag)
            )));
        }
    }
    let has_weight = face
        .variation_axes()
        .into_iter()
        .any(|axis| axis.tag == Tag::from_bytes(b"wght"));
    if has_weight {
        face.set_variation(Tag::from_bytes(b"wght"), f32::from(instance.weight))
            .ok_or_else(|| invalid("Cannot instantiate the font weight axis"))?;
    }
    let font = skrifa::FontRef::from_index(&instance.bytes, instance.index)
        .map_err(|error| invalid(format!("Invalid font directory: {error:?}")))?;
    let outlines = font.outline_glyphs();
    // Share normalized coordinates, including avar mapping, with the metrics parser.
    let coordinates: Vec<_> = face
        .variation_coordinates()
        .iter()
        .map(|value| NormalizedCoord::from_bits(value.get()))
        .collect();
    let mut retained = requested.clone();
    retained.insert(0);
    if retained.iter().any(|&gid| gid >= face.number_of_glyphs()) {
        return Err(invalid("Requested glyph is outside the font's glyph range"));
    }
    let mut result = Subset {
        bytes: Vec::new(),
        gids: BTreeMap::new(),
        widths: BTreeMap::new(),
        units: face.units_per_em(),
        bbox: [0; 4],
        ascent: face.ascender(),
        descent: face.descender(),
    };
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    let mut hmtx = Vec::new();
    let mut max_points = 0;
    let mut max_contours = 0;
    let mut advance_max = 0;
    let mut min_lsb = i16::MAX;
    let mut min_rsb = i32::MAX;
    let mut max_extent = i32::MIN;
    let mut has_bbox = false;
    for (new_gid, old_gid) in retained.into_iter().enumerate() {
        let glyph = GlyphId(old_gid);
        let mut outline = Outline::default();
        if face.tables().glyf.is_some() || face.tables().cff2.is_some() {
            // skrifa handles point attachments and CFF2 without a variation store.
            outlines
                .get(skrifa::GlyphId::new(u32::from(old_gid)))
                .ok_or_else(|| invalid(format!("Invalid outline for glyph {old_gid}")))?
                .draw(
                    DrawSettings::unhinted(skrifa::instance::Size::unscaled(), &coordinates[..]),
                    &mut outline,
                )
                .map_err(|error| invalid(format!("Cannot outline glyph {old_gid}: {error:?}")))?;
        } else {
            let drawn = if let Some(cff) = &face.tables().cff {
                cff.outline(glyph, &mut outline)
            } else {
                return Err(invalid(
                    "Unsupported font without glyf, CFF or CFF2 outlines",
                ));
            };
            match drawn {
                Ok(_) => {}
                Err(ttf_parser::CFFError::ZeroBBox) if outline.points.is_empty() => {}
                Err(error) => {
                    return Err(invalid(format!(
                        "Cannot outline glyph {old_gid}: {error:?}"
                    )));
                }
            }
        }
        outline.close();
        if let Some(error) = outline.error {
            return Err(invalid(format!("Cannot encode glyph {old_gid}: {error}")));
        }
        let bounds = outline.bounds();
        if !outline.points.is_empty() {
            if has_bbox {
                result.bbox[0] = result.bbox[0].min(bounds[0]);
                result.bbox[1] = result.bbox[1].min(bounds[1]);
                result.bbox[2] = result.bbox[2].max(bounds[2]);
                result.bbox[3] = result.bbox[3].max(bounds[3]);
            } else {
                result.bbox = bounds;
                has_bbox = true;
            }
        }
        max_points = max_points.max(outline.points.len() as u16);
        max_contours = max_contours.max(outline.ends.len() as u16);
        push_u32(&mut loca, offset(glyf.len())?);
        outline.encode(&mut glyf)?;
        pad(&mut glyf);
        let advance = face
            .glyph_hor_advance(glyph)
            .ok_or_else(|| invalid(format!("Missing advance for glyph {old_gid}")))?;
        let lsb = face
            .glyph_hor_side_bearing(glyph)
            .ok_or_else(|| invalid(format!("Missing side bearing for glyph {old_gid}")))?;
        push_u16(&mut hmtx, advance);
        push_u16(&mut hmtx, lsb as u16);
        advance_max = advance_max.max(advance);
        min_lsb = min_lsb.min(lsb);
        let extent = i32::from(lsb) + i32::from(bounds[2]) - i32::from(bounds[0]);
        min_rsb = min_rsb.min(i32::from(advance) - extent);
        max_extent = max_extent.max(extent);
        result.gids.insert(old_gid, new_gid as u16);
        result.widths.insert(old_gid, advance);
    }
    push_u32(&mut loca, offset(glyf.len())?);
    let count = result.gids.len() as u16;
    let mut head = required_table(&face, b"head", 54)?.to_vec();
    head[8..12].fill(0);
    put_u16(&mut head, 16, 0);
    for (index, value) in result.bbox.into_iter().enumerate() {
        put_u16(&mut head, 36 + index * 2, value as u16);
    }
    put_u16(&mut head, 50, 1);
    let mut hhea = required_table(&face, b"hhea", 36)?.to_vec();
    for (position, value) in [
        (4, result.ascent),
        (6, result.descent),
        (8, face.line_gap()),
        (12, min_lsb),
        (14, metric(min_rsb)?),
        (16, metric(max_extent)?),
    ] {
        put_u16(&mut hhea, position, value as u16);
    }
    put_u16(&mut hhea, 10, advance_max);
    put_u16(&mut hhea, 34, count);
    let mut maxp = vec![0; 32];
    put_u32(&mut maxp, 0, 0x0001_0000);
    put_u16(&mut maxp, 4, count);
    put_u16(&mut maxp, 6, max_points);
    put_u16(&mut maxp, 8, max_contours);
    put_u16(&mut maxp, 14, 1);
    let mut os2 = required_table(&face, b"OS/2", 68)?.to_vec();
    if has_weight {
        let axis = face
            .variation_axes()
            .into_iter()
            .find(|axis| axis.tag == Tag::from_bytes(b"wght"))
            .ok_or_else(|| invalid("Missing weight axis"))?;
        let weight = f32::from(instance.weight).clamp(axis.min_value, axis.max_value) as u16;
        put_u16(&mut os2, 4, weight);
    }
    if os2.len() >= 78 {
        put_u16(&mut os2, 68, result.ascent as u16);
        put_u16(&mut os2, 70, result.descent as u16);
        put_u16(&mut os2, 72, face.line_gap() as u16);
        put_u16(
            &mut os2,
            74,
            result.bbox[3].max(result.ascent).max(0) as u16,
        );
        put_u16(
            &mut os2,
            76,
            (-i32::from(result.bbox[1].min(result.descent))).max(0) as u16,
        );
    }
    let mut post = vec![0; 32];
    if let Some(source) = face.raw_face().table(Tag::from_bytes(b"post"))
        && source.len() >= 32
    {
        post.copy_from_slice(&source[..32]);
    }
    put_u32(&mut post, 0, 0x0003_0000);
    let name = subset_name(&face, postscript_name)?;
    result.bytes = sfnt(BTreeMap::from([
        (*b"OS/2", os2),
        (*b"cmap", subset_cmap(&face, &result.gids)),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ]))?;
    Ok(result)
}

fn invalid(message: impl Into<String>) -> PdfError {
    PdfError::Invalid(message.into())
}

pub(crate) fn check_permissions(face: &Face<'_>) -> Result<()> {
    match face.permissions() {
        Some(ttf_parser::Permissions::Installable)
        | Some(ttf_parser::Permissions::PreviewAndPrint)
        | Some(ttf_parser::Permissions::Editable) => {}
        Some(ttf_parser::Permissions::Restricted) => {
            return Err(invalid("Font fsType prohibits embedding"));
        }
        None => return Err(invalid("Missing or invalid OS/2 embedding permissions")),
    }
    if !face.is_subsetting_allowed() {
        return Err(invalid("Font fsType prohibits subsetting"));
    }
    if !face.is_outline_embedding_allowed() {
        return Err(invalid("Font fsType permits bitmap embedding only"));
    }
    Ok(())
}

fn required_table<'a>(face: &Face<'a>, tag: &[u8; 4], minimum: usize) -> Result<&'a [u8]> {
    face.raw_face()
        .table(Tag::from_bytes(tag))
        .filter(|data| data.len() >= minimum)
        .ok_or_else(|| {
            invalid(format!(
                "Missing or truncated {} table",
                String::from_utf8_lossy(tag)
            ))
        })
}

#[derive(Default)]
struct Outline {
    points: Vec<(i16, i16, bool)>,
    ends: Vec<u16>,
    start: usize,
    current: [f64; 2],
    error: Option<&'static str>,
}

impl Outline {
    fn point(&mut self, point: [f64; 2], on_curve: bool) {
        if self.error.is_some() {
            return;
        }
        if self.points.len() == usize::from(u16::MAX) {
            self.error = Some("too many TrueType outline points");
            return;
        }
        let [x, y] = point.map(f64::round);
        if [x, y]
            .iter()
            .any(|&value| !value.is_finite() || value < -32768.0 || value > 32767.0)
        {
            self.error = Some("outline coordinates exceed the TrueType range");
            return;
        }
        self.points.push((x as i16, y as i16, on_curve));
    }

    fn cubic(&mut self, points: [[f64; 2]; 4], depth: u8) {
        if self.error.is_some() {
            return;
        }
        let [a, b, c, d] = points;
        let control = [
            (3.0 * b[0] + 3.0 * c[0] - a[0] - d[0]) / 4.0,
            (3.0 * b[1] + 3.0 * c[1] - a[1] - d[1]) / 4.0,
        ];
        let error = [
            b[0] - (a[0] + 2.0 * control[0]) / 3.0,
            b[1] - (a[1] + 2.0 * control[1]) / 3.0,
        ];
        // The degree-elevated control hull bounds error to 0.25 units before rounding.
        if error[0].hypot(error[1]) <= 0.25 {
            self.point(control, false);
            self.point(d, true);
            return;
        }
        if depth == 16 || points.iter().flatten().any(|value| !value.is_finite()) {
            self.error = Some("cubic outline cannot meet the quadratic error bound");
            return;
        }
        let ab = midpoint(a, b);
        let bc = midpoint(b, c);
        let cd = midpoint(c, d);
        let abc = midpoint(ab, bc);
        let bcd = midpoint(bc, cd);
        let middle = midpoint(abc, bcd);
        self.cubic([a, ab, abc, middle], depth + 1);
        self.cubic([middle, bcd, cd, d], depth + 1);
    }

    fn bounds(&self) -> [i16; 4] {
        let Some(&(x, y, _)) = self.points.first() else {
            return [0; 4];
        };
        self.points.iter().fold([x, y, x, y], |bounds, &(x, y, _)| {
            [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x),
                bounds[3].max(y),
            ]
        })
    }

    fn encode(&self, bytes: &mut Vec<u8>) -> Result<()> {
        if self.points.is_empty() {
            return Ok(());
        }
        push_u16(bytes, self.ends.len() as u16);
        for value in self.bounds() {
            push_u16(bytes, value as u16);
        }
        for &end in &self.ends {
            push_u16(bytes, end);
        }
        push_u16(bytes, 0);
        // Flattened composite contours can overlap.
        bytes.extend(
            self.points
                .iter()
                .enumerate()
                .map(|(index, point)| u8::from(point.2) | if index == 0 { 0x40 } else { 0 }),
        );
        let mut previous = 0;
        for &(x, _, _) in &self.points {
            push_u16(bytes, metric(i32::from(x) - previous)? as u16);
            previous = i32::from(x);
        }
        previous = 0;
        for &(_, y, _) in &self.points {
            push_u16(bytes, metric(i32::from(y) - previous)? as u16);
            previous = i32::from(y);
        }
        Ok(())
    }
}

fn midpoint(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]
}

impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.current = [f64::from(x), f64::from(y)];
        self.point(self.current, true);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.current = [f64::from(x), f64::from(y)];
        self.point(self.current, true);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.point([f64::from(x1), f64::from(y1)], false);
        self.line_to(x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let end = [f64::from(x), f64::from(y)];
        self.cubic(
            [
                self.current,
                [f64::from(x1), f64::from(y1)],
                [f64::from(x2), f64::from(y2)],
                end,
            ],
            0,
        );
        self.current = end;
    }

    fn close(&mut self) {
        if self.points.len() > self.start {
            if self.ends.len() == i16::MAX as usize {
                self.error = Some("too many TrueType contours");
                return;
            }
            self.ends.push((self.points.len() - 1) as u16);
            self.start = self.points.len();
        }
    }
}

impl skrifa::outline::OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        OutlineBuilder::move_to(self, x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        OutlineBuilder::line_to(self, x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        OutlineBuilder::quad_to(self, x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        OutlineBuilder::curve_to(self, x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        OutlineBuilder::close(self);
    }
}

fn subset_cmap(face: &Face<'_>, gids: &BTreeMap<u16, u16>) -> Vec<u8> {
    let mut mapping = BTreeMap::new();
    if let Some(cmap) = face.tables().cmap {
        for subtable in cmap
            .subtables
            .into_iter()
            .filter(|table| table.is_unicode())
        {
            subtable.codepoints(|code| {
                if let Some(new) = char::from_u32(code)
                    .and_then(|value| face.glyph_index(value))
                    .and_then(|gid| gids.get(&gid.0))
                {
                    mapping.insert(code, *new);
                }
            });
        }
    }
    let mut bytes = Vec::new();
    for value in [0, 1, 3, 10] {
        push_u16(&mut bytes, value);
    }
    push_u32(&mut bytes, 12);
    push_u16(&mut bytes, 12);
    push_u16(&mut bytes, 0);
    push_u32(&mut bytes, 16 + mapping.len() as u32 * 12);
    push_u32(&mut bytes, 0);
    push_u32(&mut bytes, mapping.len() as u32);
    for (code, gid) in mapping {
        push_u32(&mut bytes, code);
        push_u32(&mut bytes, code);
        push_u32(&mut bytes, u32::from(gid));
    }
    bytes
}

fn subset_name(face: &Face<'_>, postscript_name: &str) -> Result<Vec<u8>> {
    let mut records = Vec::new();
    let mut strings = Vec::new();
    // Preserve copyright, license and descriptive names while replacing every PS name.
    for name in face
        .names()
        .into_iter()
        .filter(|name| name.name_id != 6 && name.language_id < 0x8000)
    {
        records.push([
            name.platform_id as u16,
            name.encoding_id,
            name.language_id,
            name.name_id,
            u16::try_from(name.name.len()).map_err(|_| invalid("Font name is too long"))?,
            u16::try_from(strings.len()).map_err(|_| invalid("Font names exceed table limits"))?,
        ]);
        strings.extend(name.name);
    }
    let text: Vec<_> = postscript_name
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    records.push([
        3,
        1,
        0x0409,
        6,
        text.len() as u16,
        u16::try_from(strings.len()).map_err(|_| invalid("Font names exceed table limits"))?,
    ]);
    strings.extend(text);
    records.sort_unstable();
    let mut bytes = Vec::new();
    push_u16(&mut bytes, 0);
    push_u16(&mut bytes, records.len() as u16);
    push_u16(
        &mut bytes,
        u16::try_from(6 + records.len() * 12).map_err(|_| invalid("Too many font names"))?,
    );
    for record in records {
        for value in record {
            push_u16(&mut bytes, value);
        }
    }
    bytes.extend(strings);
    Ok(bytes)
}

fn metric(value: i32) -> Result<i16> {
    i16::try_from(value).map_err(|_| invalid("Instantiated font exceeds TrueType metric range"))
}

fn offset(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| invalid("Subset exceeds the SFNT size limit"))
}

fn push_u16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend(value.to_be_bytes());
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend(value.to_be_bytes());
}

fn put_u16(bytes: &mut [u8], position: usize, value: u16) {
    bytes[position..position + 2].copy_from_slice(&value.to_be_bytes());
}

fn put_u32(bytes: &mut [u8], position: usize, value: u32) {
    bytes[position..position + 4].copy_from_slice(&value.to_be_bytes());
}

fn pad(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

fn sfnt(tables: BTreeMap<[u8; 4], Vec<u8>>) -> Result<Vec<u8>> {
    let count = tables.len() as u16;
    let mut bytes = vec![0; 12 + tables.len() * 16];
    put_u32(&mut bytes, 0, 0x0001_0000);
    put_u16(&mut bytes, 4, count);
    let selector = count.ilog2() as u16;
    let search_range = (1 << selector) * 16;
    put_u16(&mut bytes, 6, search_range);
    put_u16(&mut bytes, 8, selector);
    put_u16(&mut bytes, 10, count * 16 - search_range);
    let mut head_offset = None;
    for (index, (tag, data)) in tables.into_iter().enumerate() {
        let position = 12 + index * 16;
        let start = bytes.len();
        bytes[position..position + 4].copy_from_slice(&tag);
        put_u32(&mut bytes, position + 4, checksum(&data));
        put_u32(&mut bytes, position + 8, offset(start)?);
        put_u32(&mut bytes, position + 12, offset(data.len())?);
        if tag == *b"head" {
            head_offset = Some(start);
        }
        bytes.extend(data);
        pad(&mut bytes);
    }
    let adjustment = 0xb1b0_afba_u32.wrapping_sub(checksum(&bytes));
    let head_offset = head_offset.ok_or_else(|| invalid("Missing subset head table"))?;
    put_u32(&mut bytes, head_offset + 8, adjustment);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::fonts::{FontBook, TextSpan};

    const SUBSET_NAME: &str = "ABCDEF+SubsetTest";

    fn tables() -> BTreeMap<[u8; 4], Vec<u8>> {
        let mut head = vec![0; 54];
        put_u32(&mut head, 0, 0x0001_0000);
        put_u32(&mut head, 12, 0x5f0f_3cf5);
        put_u16(&mut head, 18, 1000);
        put_u16(&mut head, 50, 1);
        let mut hhea = vec![0; 36];
        put_u32(&mut hhea, 0, 0x0001_0000);
        put_u16(&mut hhea, 4, 800);
        put_u16(&mut hhea, 6, (-200i16) as u16);
        put_u16(&mut hhea, 34, 5);
        let mut hmtx = Vec::new();
        for advance in [400, 500, 250, 700, 900] {
            push_u16(&mut hmtx, advance);
            push_u16(&mut hmtx, 0);
        }
        let mut maxp = vec![0; 32];
        put_u32(&mut maxp, 0, 0x0001_0000);
        for (position, value) in [
            (4, 5),
            (6, 3),
            (8, 1),
            (10, 12),
            (12, 4),
            (14, 1),
            (28, 2),
            (30, 2),
        ] {
            put_u16(&mut maxp, position, value);
        }
        let mut os2 = vec![0; 96];
        for (position, value) in [
            (0, 4),
            (4, 400),
            (6, 5),
            (62, 0x40),
            (68, 800),
            (70, (-200i16) as u16),
            (74, 800),
            (76, 200),
        ] {
            put_u16(&mut os2, position, value);
        }
        let mut triangle = Outline::default();
        triangle.move_to(0.0, 0.0);
        triangle.line_to(100.0, 0.0);
        triangle.line_to(0.0, 100.0);
        triangle.close();
        let mut glyf = Vec::new();
        triangle.encode(&mut glyf).unwrap();
        pad(&mut glyf);
        let simple_end = glyf.len() as u32;
        // Glyph 3 uses two translated copies of glyph 1.
        for value in [0xffff, 0, 0, 300, 100, 0x23, 1, 0, 0, 0x03, 1, 200, 0] {
            push_u16(&mut glyf, value);
        }
        pad(&mut glyf);
        let compound_end = glyf.len() as u32;
        // Glyph 4 attaches glyph 1 point 0 to parent glyph 3 point 4 (300, 0).
        for value in [0xffff, 0, 0, 400, 100, 0x23, 3, 0, 0, 0x01, 1, 4, 0] {
            push_u16(&mut glyf, value);
        }
        pad(&mut glyf);
        let mut loca = Vec::new();
        for value in [
            0,
            0,
            simple_end,
            simple_end,
            compound_end,
            glyf.len() as u32,
        ] {
            push_u32(&mut loca, value);
        }
        let mut cmap = Vec::new();
        for value in [0, 1, 3, 10] {
            push_u16(&mut cmap, value);
        }
        push_u32(&mut cmap, 12);
        push_u16(&mut cmap, 12);
        push_u16(&mut cmap, 0);
        for value in [28, 0, 1, 65, 68, 1] {
            push_u32(&mut cmap, value);
        }
        let mut name = Vec::new();
        let text: Vec<_> = "SubsetTest"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        for value in [0, 4, 54] {
            push_u16(&mut name, value);
        }
        for id in [1, 2, 4, 6] {
            for value in [3, 1, 0x0409, id, text.len() as u16, 0] {
                push_u16(&mut name, value);
            }
        }
        name.extend(text);
        let mut post = vec![0; 32];
        put_u32(&mut post, 0, 0x0003_0000);
        BTreeMap::from([
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"maxp", maxp),
            (*b"OS/2", os2),
            (*b"glyf", glyf),
            (*b"loca", loca),
            (*b"cmap", cmap),
            (*b"name", name),
            (*b"post", post),
        ])
    }

    fn instance(bytes: Vec<u8>, index: u32, weight: u16) -> Arc<FaceInstance> {
        let parsed = Face::parse(&bytes, index).unwrap();
        let family = [16, 1]
            .into_iter()
            .find_map(|id| {
                parsed
                    .names()
                    .into_iter()
                    .find(|name| name.name_id == id && name.is_unicode())
                    .and_then(|name| name.to_string())
            })
            .unwrap();
        let mut book = FontBook::empty();
        book.add_face(bytes, index).unwrap();
        let line = book
            .shape_one(
                TextSpan {
                    text: "A",
                    family: &family,
                    fallbacks: &[],
                    weight,
                    italic: false,
                    color: crate::Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                    background: None,
                    underline: false,
                    strikethrough: false,
                },
                16.0,
            )
            .unwrap();
        line.glyphs[0].face.clone()
    }

    fn collection(fonts: [Vec<u8>; 2]) -> Vec<u8> {
        let mut bytes = b"ttcf".to_vec();
        for value in [0x0001_0000, 2, 20, 20 + fonts[0].len() as u32] {
            push_u32(&mut bytes, value);
        }
        for mut font in fonts {
            let start = bytes.len() as u32;
            let count = u16::from_be_bytes([font[4], font[5]]) as usize;
            for record in 0..count {
                let position = 12 + record * 16 + 8;
                let old = u32::from_be_bytes(font[position..position + 4].try_into().unwrap());
                put_u32(&mut font, position, old + start);
            }
            bytes.extend(font);
        }
        bytes
    }

    #[test]
    fn subsets_collection_and_resolves_nested_point_attachments() {
        let first = sfnt(tables()).unwrap();
        let mut second = tables();
        put_u16(second.get_mut(b"hmtx").unwrap(), 16, 975);
        let source = instance(collection([first, sfnt(second).unwrap()]), 1, 400);
        let subset = subset(&source, &BTreeSet::from([2, 4]), SUBSET_NAME).unwrap();
        assert_eq!(subset.gids, BTreeMap::from([(0, 0), (2, 1), (4, 2)]));
        assert_eq!(
            subset.widths,
            BTreeMap::from([(0, 400), (2, 250), (4, 975)])
        );
        assert_eq!(subset.units, 1000);
        assert_eq!(subset.bbox, [0, 0, 400, 100]);
        assert_eq!((subset.ascent, subset.descent), (800, -200));
        assert_eq!(checksum(&subset.bytes), 0xb1b0_afba);
        let font = Face::parse(&subset.bytes, 0).unwrap();
        assert_eq!(font.number_of_glyphs(), 3);
        assert_eq!(font.glyph_index('D'), Some(GlyphId(2)));
        assert_eq!(font.glyph_index('A'), None);
        assert_eq!(font.glyph_hor_advance(GlyphId(2)), Some(975));
        let mut outline = Outline::default();
        assert!(font.outline_glyph(GlyphId(1), &mut outline).is_none());
        font.outline_glyph(GlyphId(2), &mut outline).unwrap();
        assert_eq!(outline.ends.len(), 3);
        assert!(outline.points.contains(&(300, 0, true)));
        assert!(outline.points.contains(&(400, 0, true)));
        assert!(
            font.names()
                .into_iter()
                .filter(|name| name.name_id == 6)
                .all(|name| name.to_string().as_deref() == Some(SUBSET_NAME))
        );
        for record in font.raw_face().table_records {
            let mut data = font.raw_face().table(record.tag).unwrap().to_vec();
            if record.tag == Tag::from_bytes(b"head") {
                data[8..12].fill(0);
            }
            assert_eq!(checksum(&data), record.check_sum);
            assert_eq!(record.offset % 4, 0);
        }
    }

    #[test]
    fn checks_embedding_permissions_without_bypassing_missing_or_invalid_os2() {
        for bits in [2, 0x100, 0x200, 0x0c] {
            let mut fixture = tables();
            put_u16(fixture.get_mut(b"OS/2").unwrap(), 8, bits);
            let mut source = instance(sfnt(tables()).unwrap(), 0, 400);
            Arc::get_mut(&mut source).unwrap().bytes = sfnt(fixture).unwrap().into();
            assert!(
                subset(&source, &BTreeSet::from([1]), SUBSET_NAME).is_err(),
                "fsType {bits:#x}"
            );
        }
        for bits in [0, 4, 8] {
            let mut fixture = tables();
            put_u16(fixture.get_mut(b"OS/2").unwrap(), 8, bits);
            let source = instance(sfnt(fixture).unwrap(), 0, 400);
            let subset = subset(&source, &BTreeSet::from([1]), SUBSET_NAME).unwrap();
            let font = Face::parse(&subset.bytes, 0).unwrap();
            assert_eq!(
                &font.raw_face().table(Tag::from_bytes(b"OS/2")).unwrap()[8..10],
                &bits.to_be_bytes()
            );
        }
        for os2 in [None, Some(vec![0; 9])] {
            let mut fixture = tables();
            fixture.remove(b"OS/2");
            if let Some(os2) = os2 {
                fixture.insert(*b"OS/2", os2);
            }
            let mut source = instance(sfnt(tables()).unwrap(), 0, 400);
            Arc::get_mut(&mut source).unwrap().bytes = sfnt(fixture).unwrap().into();
            assert!(subset(&source, &BTreeSet::from([1]), SUBSET_NAME).is_err());
        }
    }

    fn variable_tables() -> BTreeMap<[u8; 4], Vec<u8>> {
        let mut fixture = tables();
        let mut fvar = Vec::new();
        push_u32(&mut fvar, 0x0001_0000);
        for value in [16, 2, 1, 20, 0, 8] {
            push_u16(&mut fvar, value);
        }
        fvar.extend(b"wght");
        for value in [100, 400, 900] {
            push_u32(&mut fvar, value << 16);
        }
        for value in [0, 256] {
            push_u16(&mut fvar, value);
        }
        fixture.insert(*b"fvar", fvar);
        let mut gvar = Vec::new();
        push_u32(&mut gvar, 0x0001_0000);
        push_u16(&mut gvar, 1);
        push_u16(&mut gvar, 0);
        push_u32(&mut gvar, 44);
        push_u16(&mut gvar, 5);
        push_u16(&mut gvar, 1);
        push_u32(&mut gvar, 44);
        // One embedded peak tuple for glyph 1, including four phantom points.
        for value in [0, 0, 20, 20, 20, 20] {
            push_u32(&mut gvar, value);
        }
        for value in [1, 10, 10, 0xa000, 0x4000] {
            push_u16(&mut gvar, value);
        }
        // Move the triangle's right point and advance phantom by 100 at wght=900.
        gvar.extend([0, 6, 0, 100, 0, 0, 100, 0, 0, 0x86]);
        fixture.insert(*b"gvar", gvar);
        fixture
    }

    #[test]
    fn instantiates_weight_outlines_and_phantom_advances() {
        let bytes = sfnt(variable_tables()).unwrap();
        for (weight, expected_x, expected_advance) in
            [(400, 100, 500), (650, 150, 550), (900, 200, 600)]
        {
            let source = instance(bytes.clone(), 0, weight);
            let subset = subset(&source, &BTreeSet::from([1]), SUBSET_NAME).unwrap();
            assert_eq!(subset.widths[&1], expected_advance);
            let font = Face::parse(&subset.bytes, 0).unwrap();
            assert!(!font.is_variable());
            assert!(font.raw_face().table(Tag::from_bytes(b"gvar")).is_none());
            assert_eq!(font.weight().to_number(), weight);
            let mut outline = Outline::default();
            font.outline_glyph(GlyphId(1), &mut outline).unwrap();
            assert_eq!(outline.bounds(), [0, 0, expected_x, 100]);
            assert_eq!(font.glyph_hor_advance(GlyphId(1)), Some(expected_advance));
        }
    }

    fn cff_tables(version: u8) -> BTreeMap<[u8; 4], Vec<u8>> {
        let mut fixture = tables();
        fixture.remove(b"glyf");
        fixture.remove(b"loca");
        // (0,0) move; cubic through (0,100), (100,100), (100,0).
        let mut curve = vec![139, 139, 21, 139, 239, 239, 139, 139, 39, 8];
        let mut cff = if version == 1 {
            curve.push(14);
            // Header, Name INDEX, Top DICT INDEX with CharStrings offset 21,
            // String INDEX and Global Subr INDEX.
            vec![
                1, 0, 4, 1, 0, 1, 1, 1, 2, b'T', 0, 1, 1, 1, 3, 160, 17, 0, 0, 0, 0,
            ]
        } else {
            // Header, Top DICT with CharStrings offset 11, Global Subr INDEX.
            vec![2, 0, 5, 0, 2, 150, 17, 0, 0, 0, 0]
        };
        let empty = if version == 1 { vec![14] } else { Vec::new() };
        let glyphs = [&empty, &curve, &empty, &curve, &curve];
        if version == 1 {
            push_u16(&mut cff, 5);
        } else {
            push_u32(&mut cff, 5);
        }
        cff.push(1);
        let mut next = 1;
        cff.push(next);
        for glyph in glyphs {
            next += glyph.len() as u8;
            cff.push(next);
        }
        for glyph in glyphs {
            cff.extend(glyph);
        }
        fixture.insert(if version == 1 { *b"CFF " } else { *b"CFF2" }, cff);
        fixture
    }

    #[test]
    fn converts_cff_and_cff2_cubics_and_keeps_empty_glyphs() {
        for version in [1, 2] {
            let bytes = sfnt(cff_tables(version)).unwrap();
            let source = instance(bytes, 0, 400);
            let subset = subset(&source, &BTreeSet::from([1, 2]), SUBSET_NAME).unwrap();
            let font = Face::parse(&subset.bytes, 0).unwrap();
            assert!(font.tables().glyf.is_some());
            assert!(font.tables().cff.is_none());
            assert!(font.tables().cff2.is_none());
            let mut outline = Outline::default();
            font.outline_glyph(GlyphId(1), &mut outline).unwrap();
            assert!(outline.points.iter().any(|point| !point.2));
            assert!(outline.bounds()[3] >= 75);
            assert!(
                font.outline_glyph(GlyphId(2), &mut Outline::default())
                    .is_none()
            );
        }
    }

    #[test]
    fn cubic_conversion_stays_within_one_font_unit_after_rounding() {
        let mut outline = Outline::default();
        outline.move_to(0.0, 0.0);
        outline.curve_to(0.0, 1000.0, 1000.0, -1000.0, 1000.0, 0.0);
        assert!(outline.error.is_none());
        let segments = (outline.points.len() - 1) / 2;
        // Symmetric cubic halves have equal subdivision depth.
        for segment in 0..segments {
            let [a, b, c] = [
                outline.points[2 * segment],
                outline.points[2 * segment + 1],
                outline.points[2 * segment + 2],
            ];
            for sample in 0..=100 {
                let local = sample as f64 / 100.0;
                let t = (segment as f64 + local) / segments as f64;
                let x = 3000.0 * (1.0 - t) * t * t + 1000.0 * t.powi(3);
                let y = 3000.0 * (1.0 - t).powi(2) * t - 3000.0 * (1.0 - t) * t * t;
                let qx = (1.0 - local).powi(2) * f64::from(a.0)
                    + 2.0 * (1.0 - local) * local * f64::from(b.0)
                    + local * local * f64::from(c.0);
                let qy = (1.0 - local).powi(2) * f64::from(a.1)
                    + 2.0 * (1.0 - local) * local * f64::from(b.1)
                    + local * local * f64::from(c.1);
                assert!((x - qx).hypot(y - qy) < 1.0);
            }
        }
    }

    #[test]
    fn rejects_invalid_glyphs_broken_outlines_and_unsupported_fonts() {
        let source = instance(sfnt(tables()).unwrap(), 0, 400);
        assert!(subset(&source, &BTreeSet::from([5]), SUBSET_NAME).is_err());
        assert!(subset(&source, &BTreeSet::new(), "bad/name").is_err());
        let empty = subset(&source, &BTreeSet::new(), SUBSET_NAME).unwrap();
        assert_eq!(empty.gids, BTreeMap::from([(0, 0)]));
        for tag in [*b"glyf", *b"fvar"] {
            let mut fixture = tables();
            fixture.insert(tag, vec![0]);
            let mut source = instance(sfnt(tables()).unwrap(), 0, 400);
            Arc::get_mut(&mut source).unwrap().bytes = sfnt(fixture).unwrap().into();
            assert!(subset(&source, &BTreeSet::from([1]), SUBSET_NAME).is_err());
        }
        let mut fixture = tables();
        fixture.remove(b"glyf");
        let mut source = instance(sfnt(tables()).unwrap(), 0, 400);
        Arc::get_mut(&mut source).unwrap().bytes = sfnt(fixture).unwrap().into();
        assert!(subset(&source, &BTreeSet::from([1]), SUBSET_NAME).is_err());
    }

    #[test]
    #[ignore = "requires WEFTLEAF_SUBSET_TEST_FONT pointing to an embeddable font"]
    fn subsets_external_font() {
        let path = std::env::var("WEFTLEAF_SUBSET_TEST_FONT").unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let original = Face::parse(&bytes, 0).unwrap();
        let requested = (0..original.number_of_glyphs()).collect();
        for weight in [400, 700, 900] {
            let source = instance(bytes.clone(), 0, weight);
            let subset = subset(&source, &requested, SUBSET_NAME).unwrap();
            let font = Face::parse(&subset.bytes, 0).unwrap();
            assert_eq!(font.number_of_glyphs(), original.number_of_glyphs());
            assert_eq!(checksum(&subset.bytes), 0xb1b0_afba);
            for (&old, &new) in &subset.gids {
                assert_eq!(
                    font.glyph_hor_advance(GlyphId(new)),
                    Some(subset.widths[&old])
                );
                let mut outline = Outline::default();
                font.outline_glyph(GlyphId(new), &mut outline);
                assert!(outline.error.is_none());
            }
            eprintln!(
                "{} glyphs at weight {weight}, {} bytes, bounds {:?}: {path}",
                font.number_of_glyphs(),
                subset.bytes.len(),
                subset.bbox
            );
        }
    }
}
