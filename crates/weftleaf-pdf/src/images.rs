use crate::{PdfError, Result};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::{bytestream::ZCursor, options::DecoderOptions};

const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 16_000_000;
const MAX_JPEG_BYTES: usize = 64 * 1024 * 1024;
const MAX_SCANS: usize = 64;
const MAX_MARKERS: usize = 4096;

#[derive(Debug)]
pub(crate) struct PdfImage {
    pub width: u32,
    pub height: u32,
    /// EXIF orientation of the encoded pixels, applied by the writer.
    pub orientation: u8,
    pub color_space: &'static str,
    pub filter: &'static str,
    /// Additional image dictionary entries, including their leading slash.
    pub extra: String,
    pub data: Vec<u8>,
    /// Zlib-compressed, 8-bit DeviceGray alpha at the image dimensions.
    pub mask: Option<Vec<u8>>,
}

fn pixel_count(width: u32, height: u32) -> Result<usize> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || pixels > MAX_PIXELS
    {
        return Err(PdfError::Invalid(
            "image dimensions exceed supported limits".into(),
        ));
    }
    usize::try_from(pixels).map_err(|_| PdfError::Invalid("image size overflow".into()))
}

pub(crate) fn rgba(mut bytes: Vec<u8>, width: u32, height: u32) -> Result<PdfImage> {
    let pixels = pixel_count(width, height)?;
    let expected = pixels
        .checked_mul(4)
        .ok_or_else(|| PdfError::Invalid("RGBA image size overflow".into()))?;
    if bytes.len() != expected {
        return Err(PdfError::Invalid(
            "RGBA byte length does not match dimensions".into(),
        ));
    }
    let mut alpha = None;
    if bytes.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 255) {
        let mut mask = Vec::new();
        mask.try_reserve_exact(pixels)
            .map_err(|_| PdfError::Invalid("cannot allocate image alpha buffer".into()))?;
        alpha = Some(mask);
    }
    for index in 0..pixels {
        if let Some(mask) = &mut alpha {
            mask.push(bytes[index * 4 + 3]);
        }
        // Compact straight RGB in place, preserving colors even at zero alpha.
        bytes.copy_within(index * 4..index * 4 + 3, index * 3);
    }
    Ok(PdfImage {
        width,
        height,
        orientation: 1,
        color_space: "DeviceRGB",
        filter: "FlateDecode",
        extra: String::new(),
        data: crate::deflate(&bytes[..pixels * 3])?,
        mask: alpha.map(|mask| crate::deflate(&mask)).transpose()?,
    })
}

pub(crate) fn jpeg(bytes: Vec<u8>, width: u32, height: u32) -> Result<PdfImage> {
    let pixels = pixel_count(width, height)?;
    if bytes.len() > MAX_JPEG_BYTES || !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(PdfError::Invalid("invalid or oversized JPEG input".into()));
    }
    let (orientation, color_space, extra) = inspect_jpeg(&bytes, width, height)?;
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(MAX_DIMENSION as usize)
        .set_max_height(MAX_DIMENSION as usize)
        .jpeg_set_max_scans(MAX_SCANS);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes.as_slice()), options);
    decoder
        .decode_headers()
        .map_err(|err| PdfError::Invalid(format!("invalid JPEG headers: {err}")))?;
    let size = decoder
        .output_buffer_size()
        .filter(|size| *size <= pixels * 4)
        .ok_or_else(|| PdfError::Invalid("invalid JPEG decoded size".into()))?;
    let mut decoded = Vec::new();
    decoded
        .try_reserve_exact(size)
        .map_err(|_| PdfError::Invalid("cannot allocate JPEG validation buffer".into()))?;
    decoded.resize(size, 0);
    decoder
        .decode_into(&mut decoded)
        .map_err(|err| PdfError::Invalid(format!("invalid JPEG image data: {err}")))?;
    Ok(PdfImage {
        width,
        height,
        orientation,
        color_space,
        filter: "DCTDecode",
        extra,
        data: bytes,
        mask: None,
    })
}

fn inspect_jpeg(bytes: &[u8], width: u32, height: u32) -> Result<(u8, &'static str, String)> {
    let mut offset = 2;
    let mut frame = None;
    let mut progressive = false;
    let mut adobe = None;
    let mut orientation = None;
    let mut scans = 0;
    let mut restart_interval = 0;
    let mut quantization = [None; 4];
    let mut huffman = [[false; 4]; 2];
    let mut coefficients = [[-1_i8; 64]; 4];
    for _ in 0..MAX_MARKERS {
        if bytes.get(offset) != Some(&0xff) {
            return Err(PdfError::Invalid(
                "missing JPEG marker or end of image".into(),
            ));
        }
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let marker = *bytes
            .get(offset)
            .ok_or_else(|| PdfError::Invalid("truncated JPEG marker".into()))?;
        offset += 1;
        if marker == 0xd9 {
            let components: &[u8] =
                frame.ok_or_else(|| PdfError::Invalid("JPEG has no frame".into()))?;
            if scans == 0
                || offset != bytes.len()
                || coefficients[..components.len() / 3]
                    .iter()
                    .any(|c| c[0] < 0)
            {
                return Err(PdfError::Invalid(
                    "incomplete JPEG or trailing image data".into(),
                ));
            }
            let rgb_ids = components.iter().step_by(3).copied().eq(*b"RGB");
            let (color_space, transform) = match (components.len() / 3, adobe) {
                (1, None | Some(0)) => ("DeviceGray", 0),
                (3, Some(0)) => ("DeviceRGB", 0),
                (3, Some(1)) => ("DeviceRGB", 1),
                (3, None) => ("DeviceRGB", u8::from(!rgb_ids)),
                (4, None | Some(0)) => ("DeviceCMYK", 0),
                (4, Some(2)) => ("DeviceCMYK", 1),
                _ => {
                    return Err(PdfError::Invalid(
                        "JPEG Adobe transform does not match components".into(),
                    ));
                }
            };
            let mut extra = format!("/DecodeParms << /ColorTransform {transform} >>");
            if color_space == "DeviceCMYK" && adobe.is_some() {
                extra.push_str(" /Decode [1 0 1 0 1 0 1 0]");
            }
            return Ok((orientation.unwrap_or(1), color_space, extra));
        }
        if !matches!(marker, 0xc0..=0xc2 | 0xc4 | 0xda | 0xdb | 0xdd | 0xe0..=0xef | 0xfe) {
            return Err(PdfError::Invalid(format!(
                "unsupported JPEG marker FF{marker:02X}"
            )));
        }
        let length_bytes = bytes
            .get(offset..offset + 2)
            .ok_or_else(|| PdfError::Invalid("truncated JPEG segment length".into()))?;
        let length = usize::from(u16::from_be_bytes([length_bytes[0], length_bytes[1]]));
        if length < 2 {
            return Err(PdfError::Invalid("invalid JPEG segment length".into()));
        }
        let segment = bytes
            .get(offset + 2..offset + length)
            .ok_or_else(|| PdfError::Invalid("truncated JPEG segment".into()))?;
        offset += length;
        match marker {
            0xdb => {
                let mut tables = segment;
                if tables.is_empty() {
                    return Err(PdfError::Invalid("empty JPEG quantization segment".into()));
                }
                while let Some(&info) = tables.first() {
                    let precision = info >> 4;
                    let index = usize::from(info & 15);
                    let stride = usize::from(precision) + 1;
                    let size = 1 + 64 * stride;
                    if precision > 1
                        || index > 3
                        || tables.len() < size
                        || tables[1..size]
                            .chunks_exact(stride)
                            .any(|value| value.iter().all(|v| *v == 0))
                    {
                        return Err(PdfError::Invalid("invalid JPEG quantization table".into()));
                    }
                    quantization[index] = Some(precision);
                    tables = &tables[size..];
                }
            }
            0xc4 => {
                let mut tables = segment;
                if tables.is_empty() {
                    return Err(PdfError::Invalid("empty JPEG Huffman segment".into()));
                }
                while let Some(&info) = tables.first() {
                    let class = usize::from(info >> 4);
                    let index = usize::from(info & 15);
                    if class > 1 || index > 3 || tables.len() < 17 {
                        return Err(PdfError::Invalid(
                            "invalid JPEG Huffman table header".into(),
                        ));
                    }
                    let counts = &tables[1..17];
                    let count: usize = counts.iter().map(|value| usize::from(*value)).sum();
                    if count == 0 || count > 256 || tables.len() < 17 + count {
                        return Err(PdfError::Invalid(
                            "invalid JPEG Huffman table length".into(),
                        ));
                    }
                    let mut available = 1_i32;
                    for &count in counts {
                        available = available * 2 - i32::from(count);
                        // JPEG reserves the all-ones code for entropy padding.
                        if available <= 0 {
                            return Err(PdfError::Invalid(
                                "oversubscribed JPEG Huffman table".into(),
                            ));
                        }
                    }
                    if tables[17..17 + count].iter().any(|value| {
                        if class == 0 {
                            *value > 11
                        } else {
                            value & 15 > 10
                        }
                    }) {
                        return Err(PdfError::Invalid("invalid JPEG Huffman symbol".into()));
                    }
                    huffman[class][index] = true;
                    tables = &tables[17 + count..];
                }
            }
            0xc0..=0xc2 => {
                if frame.is_some()
                    || segment.len() < 6
                    || segment[0] != 8
                    || !matches!(segment[5], 1 | 3 | 4)
                    || segment.len() != 6 + usize::from(segment[5]) * 3
                {
                    return Err(PdfError::Invalid(
                        "unsupported or invalid JPEG frame".into(),
                    ));
                }
                let encoded_height = u32::from(u16::from_be_bytes([segment[1], segment[2]]));
                let encoded_width = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
                if (encoded_width, encoded_height) != (width, height) {
                    return Err(PdfError::Invalid(
                        "JPEG dimensions do not match supplied dimensions".into(),
                    ));
                }
                let components = &segment[6..];
                for (index, component) in components.as_chunks::<3>().0.iter().enumerate() {
                    if !(1..=4).contains(&(component[1] >> 4))
                        || !(1..=4).contains(&(component[1] & 15))
                        || component[2] > 3
                        || components[..index * 3]
                            .iter()
                            .step_by(3)
                            .any(|id| *id == component[0])
                    {
                        return Err(PdfError::Invalid("invalid JPEG frame component".into()));
                    }
                }
                frame = Some(components);
                progressive = marker == 0xc2;
            }
            0xda => {
                let components =
                    frame.ok_or_else(|| PdfError::Invalid("JPEG scan precedes frame".into()))?;
                scans += 1;
                if scans > MAX_SCANS
                    || segment.is_empty()
                    || segment[0] == 0
                    || usize::from(segment[0]) > components.len() / 3
                    || segment.len() != 4 + usize::from(segment[0]) * 2
                {
                    return Err(PdfError::Invalid(
                        "invalid JPEG scan header or scan limit exceeded".into(),
                    ));
                }
                let selectors = &segment[1..segment.len() - 3];
                let tail = &segment[segment.len() - 3..];
                let (start, end, high, low) = (tail[0], tail[1], tail[2] >> 4, tail[2] & 15);
                if (!progressive && tail != [0, 63, 0])
                    || start > end
                    || end > 63
                    || high > 13
                    || low > 13
                    || (progressive && ((start == 0 && end != 0) || (start > 0 && segment[0] != 1)))
                    || (high != 0 && high != low + 1)
                {
                    return Err(PdfError::Invalid("invalid JPEG spectral selection".into()));
                }
                for (index, selector) in selectors.as_chunks::<2>().0.iter().enumerate() {
                    let component = components
                        .iter()
                        .step_by(3)
                        .position(|id| *id == selector[0])
                        .ok_or_else(|| PdfError::Invalid("unknown JPEG scan component".into()))?;
                    if selector[1] >> 4 > 3
                        || selector[1] & 15 > 3
                        || selectors[..index * 2]
                            .iter()
                            .step_by(2)
                            .any(|id| *id == selector[0])
                        || (start > 0 && coefficients[component][0] < 0)
                    {
                        return Err(PdfError::Invalid("invalid JPEG scan component".into()));
                    }
                    if quantization[usize::from(components[component * 3 + 2])].is_none()
                        || (start == 0 && high == 0 && !huffman[0][usize::from(selector[1] >> 4)])
                        || (end > 0 && !huffman[1][usize::from(selector[1] & 15)])
                    {
                        return Err(PdfError::Invalid(
                            "JPEG scan references an undefined table".into(),
                        ));
                    }
                    for coefficient in
                        &mut coefficients[component][usize::from(start)..=usize::from(end)]
                    {
                        let previous = if high == 0 { -1 } else { high as i8 };
                        if *coefficient != previous {
                            return Err(PdfError::Invalid("invalid JPEG scan progression".into()));
                        }
                        *coefficient = low as i8;
                    }
                }
                offset = scan_end(bytes, offset, restart_interval)?;
            }
            0xdd => {
                if segment.len() != 2 {
                    return Err(PdfError::Invalid("invalid JPEG restart interval".into()));
                }
                restart_interval = u16::from_be_bytes([segment[0], segment[1]]);
            }
            0xe1 if segment.starts_with(b"Exif\0\0") => {
                let value = exif_orientation(&segment[6..])?;
                if let Some(value) = value {
                    if orientation.is_some_and(|old| old != value) {
                        return Err(PdfError::Invalid("conflicting EXIF orientation".into()));
                    }
                    orientation = Some(value);
                }
            }
            0xee if segment.starts_with(b"Adobe") => {
                if segment.len() != 12
                    || segment[11] > 2
                    || adobe.is_some_and(|old| old != segment[11])
                {
                    return Err(PdfError::Invalid("invalid JPEG Adobe marker".into()));
                }
                adobe = Some(segment[11]);
            }
            _ => {}
        }
    }
    Err(PdfError::Invalid("JPEG marker limit exceeded".into()))
}

fn scan_end(bytes: &[u8], mut offset: usize, restart_interval: u16) -> Result<usize> {
    let mut entropy_bytes = 0;
    let mut restart = 0;
    while let Some(&byte) = bytes.get(offset) {
        if byte != 0xff {
            entropy_bytes += 1;
            offset += 1;
            continue;
        }
        let marker_offset = offset;
        offset += 1;
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let marker = *bytes
            .get(offset)
            .ok_or_else(|| PdfError::Invalid("truncated JPEG entropy marker".into()))?;
        offset += 1;
        match marker {
            0 if offset == marker_offset + 2 => entropy_bytes += 1,
            0xd0..=0xd7
                if restart_interval != 0 && marker == 0xd0 + restart && entropy_bytes > 0 =>
            {
                restart = (restart + 1) % 8;
                entropy_bytes = 0;
            }
            0 | 0xd0..=0xd7 => {
                return Err(PdfError::Invalid(
                    "invalid JPEG entropy or restart marker".into(),
                ));
            }
            _ if entropy_bytes > 0 => return Ok(marker_offset),
            _ => return Err(PdfError::Invalid("empty JPEG scan".into())),
        }
    }
    Err(PdfError::Invalid(
        "JPEG scan has no terminating marker".into(),
    ))
}

fn exif_orientation(tiff: &[u8]) -> Result<Option<u8>> {
    let little = match tiff.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Err(PdfError::Invalid("invalid EXIF byte order".into())),
    };
    let short = |offset: usize| -> Result<u16> {
        let value: [u8; 2] = tiff
            .get(offset..offset + 2)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| PdfError::Invalid("truncated EXIF SHORT".into()))?;
        Ok(if little {
            u16::from_le_bytes(value)
        } else {
            u16::from_be_bytes(value)
        })
    };
    let long = |offset: usize| -> Result<u32> {
        let value: [u8; 4] = tiff
            .get(offset..offset + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| PdfError::Invalid("truncated EXIF LONG".into()))?;
        Ok(if little {
            u32::from_le_bytes(value)
        } else {
            u32::from_be_bytes(value)
        })
    };
    if short(2)? != 42 {
        return Err(PdfError::Invalid("invalid EXIF TIFF header".into()));
    }
    let offset = usize::try_from(long(4)?)
        .map_err(|_| PdfError::Invalid("EXIF directory offset overflow".into()))?;
    if offset < 8 || offset > tiff.len().saturating_sub(2) {
        return Err(PdfError::Invalid(
            "EXIF directory offset out of bounds".into(),
        ));
    }
    let count = usize::from(short(offset)?);
    let end = offset + 2 + count * 12;
    if end + 4 > tiff.len() {
        return Err(PdfError::Invalid("truncated EXIF directory".into()));
    }
    let mut orientation = None;
    for entry in (offset + 2..end).step_by(12) {
        if short(entry)? == 0x0112 {
            let value = short(entry + 8)?;
            if short(entry + 2)? != 3
                || long(entry + 4)? != 1
                || !(1..=8).contains(&value)
                || orientation.is_some()
            {
                return Err(PdfError::Invalid("invalid EXIF orientation".into()));
            }
            orientation = Some(value as u8);
        }
    }
    Ok(orientation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn inflate(bytes: &[u8]) -> Vec<u8> {
        let mut result = Vec::new();
        flate2::read::ZlibDecoder::new(bytes)
            .read_to_end(&mut result)
            .unwrap();
        result
    }

    fn segment(output: &mut Vec<u8>, marker: u8, payload: &[u8]) {
        output.extend_from_slice(&[0xff, marker]);
        output.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        output.extend_from_slice(payload);
    }

    fn adobe(transform: u8) -> Vec<u8> {
        let mut result = b"Adobe\0\x64\0\0\0\0".to_vec();
        result.push(transform);
        result
    }

    // One 8x8 block per component, with zero DC and AC coefficients.
    fn fixture(ids: &[u8], frame_marker: u8, transform: Option<u8>) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        if let Some(transform) = transform {
            segment(&mut bytes, 0xee, &adobe(transform));
        }
        let mut quantization = vec![1; 65];
        quantization[0] = 0;
        segment(&mut bytes, 0xdb, &quantization);
        let mut frame = vec![8, 0, 1, 0, 1, ids.len() as u8];
        for &id in ids {
            frame.extend_from_slice(&[id, 0x11, 0]);
        }
        segment(&mut bytes, frame_marker, &frame);
        for class in [0, 0x10] {
            let mut huffman = vec![0; 18];
            huffman[0] = class;
            huffman[1] = 1;
            segment(&mut bytes, 0xc4, &huffman);
        }
        let mut scan = vec![ids.len() as u8];
        for &id in ids {
            scan.extend_from_slice(&[id, 0]);
        }
        if frame_marker == 0xc2 {
            scan.extend_from_slice(&[0, 0, 0]);
            segment(&mut bytes, 0xda, &scan);
            bytes.push(0xff >> ids.len());
            for &id in ids {
                segment(&mut bytes, 0xda, &[1, id, 0, 1, 63, 0]);
                bytes.push(0x7f);
            }
        } else {
            scan.extend_from_slice(&[0, 63, 0]);
            segment(&mut bytes, 0xda, &scan);
            bytes.push((0xff_u16 >> (ids.len() * 2)) as u8);
        }
        bytes.extend_from_slice(&[0xff, 0xd9]);
        bytes
    }

    fn with_segment(mut bytes: Vec<u8>, marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut addition = Vec::new();
        segment(&mut addition, marker, payload);
        bytes.splice(2..2, addition);
        bytes
    }

    fn exif(value: u16, little: bool) -> Vec<u8> {
        let short = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let long = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut bytes = b"Exif\0\0".to_vec();
        bytes.extend_from_slice(if little { b"II" } else { b"MM" });
        bytes.extend_from_slice(&short(42));
        bytes.extend_from_slice(&long(8));
        bytes.extend_from_slice(&short(1));
        bytes.extend_from_slice(&short(0x0112));
        bytes.extend_from_slice(&short(3));
        bytes.extend_from_slice(&long(1));
        bytes.extend_from_slice(&short(value));
        bytes.extend_from_slice(&[0; 6]);
        bytes
    }

    #[test]
    fn rgba_preserves_straight_color_and_optional_alpha() {
        let image = rgba(vec![255, 30, 10, 128, 71, 81, 91, 0], 2, 1).unwrap();
        assert_eq!(inflate(&image.data), [255, 30, 10, 71, 81, 91]);
        assert_eq!(inflate(image.mask.as_ref().unwrap()), [128, 0]);
        assert_eq!((image.width, image.height, image.orientation), (2, 1, 1));
        assert_eq!(
            (image.color_space, image.filter),
            ("DeviceRGB", "FlateDecode")
        );
        assert!(image.extra.is_empty());
        let image = rgba(vec![10, 20, 30, 255, 40, 50, 60, 255], 1, 2).unwrap();
        assert_eq!(inflate(&image.data), [10, 20, 30, 40, 50, 60]);
        assert!(image.mask.is_none());
    }

    #[test]
    fn image_dimensions_and_lengths_are_bounded() {
        for (width, height) in [
            (0, 1),
            (1, 0),
            (u32::MAX, u32::MAX),
            (16_385, 1),
            (4001, 4000),
        ] {
            assert!(rgba(Vec::new(), width, height).is_err());
            assert!(jpeg(Vec::new(), width, height).is_err());
        }
        assert_eq!(pixel_count(4000, 4000).unwrap(), MAX_PIXELS as usize);
        assert_eq!(
            pixel_count(MAX_DIMENSION, 1).unwrap(),
            MAX_DIMENSION as usize
        );
        for length in [0, 3, 5, 8] {
            assert!(rgba(vec![0; length], 1, 1).is_err());
        }
        assert!(jpeg(fixture(&[1], 0xc0, None), 2, 1).is_err());
        let mut oversized = vec![0; MAX_JPEG_BYTES + 1];
        oversized[..2].copy_from_slice(&[0xff, 0xd8]);
        assert!(jpeg(oversized, 1, 1).is_err());
    }

    #[test]
    fn jpeg_passes_through_supported_frames_and_colors() {
        for marker in [0xc0, 0xc1, 0xc2] {
            for (ids, adobe, color, transform, inverted) in [
                (&[1][..], None, "DeviceGray", 0, false),
                (&[1][..], Some(0), "DeviceGray", 0, false),
                (&[1, 2, 3][..], None, "DeviceRGB", 1, false),
                (&[1, 2, 3][..], Some(0), "DeviceRGB", 0, false),
                (&b"RGB"[..], None, "DeviceRGB", 0, false),
                (&b"RGB"[..], Some(0), "DeviceRGB", 0, false),
                (&[1, 2, 3][..], Some(1), "DeviceRGB", 1, false),
                (&b"CMYK"[..], None, "DeviceCMYK", 0, false),
                (&b"CMYK"[..], Some(0), "DeviceCMYK", 0, true),
                (&[1, 2, 3, 4][..], Some(2), "DeviceCMYK", 1, true),
            ] {
                let bytes = fixture(ids, marker, adobe);
                let image = jpeg(bytes.clone(), 1, 1).unwrap();
                assert_eq!(image.data, bytes);
                assert_eq!(image.color_space, color);
                assert_eq!(image.filter, "DCTDecode");
                assert_eq!(image.orientation, 1);
                assert!(image.mask.is_none());
                assert!(
                    image
                        .extra
                        .contains(&format!("/ColorTransform {transform}"))
                );
                assert_eq!(image.extra.contains("/Decode [1 0 1 0 1 0 1 0]"), inverted);
            }
        }
    }

    #[test]
    fn jpeg_reads_all_exif_orientations_in_both_byte_orders() {
        for little in [false, true] {
            for value in 1..=8 {
                let bytes = with_segment(fixture(&[1], 0xc0, None), 0xe1, &exif(value, little));
                let image = jpeg(bytes.clone(), 1, 1).unwrap();
                assert_eq!(image.orientation, value as u8);
                assert_eq!(image.data, bytes);
            }
        }
    }

    #[test]
    fn jpeg_rejects_malformed_exif_and_conflicting_metadata() {
        let valid = exif(1, true);
        for end in 6..valid.len() {
            let bytes = with_segment(fixture(&[1], 0xc0, None), 0xe1, &valid[..end]);
            assert!(jpeg(bytes, 1, 1).is_err(), "EXIF length {end}");
        }
        for (offset, value) in [
            (6, 0),
            (8, 0),
            (10, 255),
            (14, 255),
            (18, 4),
            (20, 2),
            (24, 0),
            (24, 9),
        ] {
            let mut malformed = valid.clone();
            malformed[offset] = value;
            let bytes = with_segment(fixture(&[1], 0xc0, None), 0xe1, &malformed);
            assert!(jpeg(bytes, 1, 1).is_err(), "EXIF offset {offset}");
        }
        let bytes = with_segment(fixture(&[1], 0xc0, None), 0xe1, &exif(1, true));
        assert!(jpeg(with_segment(bytes, 0xe1, &exif(2, false)), 1, 1).is_err());
        let bytes = fixture(&b"RGB"[..], 0xc0, Some(0));
        assert!(jpeg(with_segment(bytes, 0xee, &adobe(1)), 1, 1).is_err());
        for (ids, transform) in [
            (&[1][..], 1),
            (&b"RGB"[..], 2),
            (&b"CMYK"[..], 1),
            (&b"CMYK"[..], 3),
        ] {
            assert!(jpeg(fixture(ids, 0xc0, Some(transform)), 1, 1).is_err());
        }
    }

    #[test]
    fn jpeg_rejects_truncation_and_invalid_markers() {
        let valid = fixture(&[1, 2, 3], 0xc0, None);
        for end in 0..valid.len() {
            assert!(jpeg(valid[..end].to_vec(), 1, 1).is_err(), "length {end}");
        }
        let mut trailing = valid.clone();
        trailing.push(0);
        assert!(jpeg(trailing, 1, 1).is_err());
        for marker in [
            0, 1, 0xc3, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce, 0xcf, 0xd0,
            0xd8, 0xdc, 0xde, 0xdf,
        ] {
            assert!(jpeg(with_segment(valid.clone(), marker, &[]), 1, 1).is_err());
        }
        for length in [0_u16, 1, u16::MAX] {
            let mut bytes = valid.clone();
            bytes[4..6].copy_from_slice(&length.to_be_bytes());
            assert!(jpeg(bytes, 1, 1).is_err());
        }
        let mut empty_scan = valid.clone();
        empty_scan.remove(empty_scan.len() - 3);
        assert!(jpeg(empty_scan, 1, 1).is_err());
        let mut corrupt_entropy = valid.clone();
        let end = corrupt_entropy.len() - 3;
        corrupt_entropy.splice(end..end + 1, [0xff, 0x00]);
        assert!(jpeg(corrupt_entropy, 1, 1).is_err());
        let mut markers = vec![0xff, 0xd8];
        for _ in 0..MAX_MARKERS {
            segment(&mut markers, 0xfe, &[]);
        }
        markers.extend_from_slice(&valid[2..]);
        assert!(jpeg(markers, 1, 1).is_err());
    }

    #[test]
    fn jpeg_rejects_invalid_frames_and_scan_sequences() {
        for (marker, relative, value) in [
            (0xc0, 0, 12),
            (0xc0, 5, 2),
            (0xc0, 7, 0),
            (0xc0, 8, 4),
            (0xc0, 9, 1),
            (0xda, 0, 0),
            (0xda, 1, 99),
            (0xda, 2, 0x44),
            (0xda, 3, 1),
            (0xda, 7, 1),
            (0xda, 8, 64),
            (0xda, 9, 1),
        ] {
            let mut bytes = fixture(&[1, 2, 3], 0xc0, None);
            let start = bytes.windows(2).position(|s| s == [0xff, marker]).unwrap() + 4;
            bytes[start + relative] = value;
            assert!(
                jpeg(bytes, 1, 1).is_err(),
                "marker {marker:x} offset {relative}"
            );
        }
        let mut bytes = fixture(&[1], 0xc2, None);
        let scan = bytes.windows(2).position(|s| s == [0xff, 0xda]).unwrap();
        bytes[scan + 9] = 0x10;
        assert!(jpeg(bytes, 1, 1).is_err());
    }

    #[test]
    fn jpeg_restart_markers_require_an_interval_and_sequence() {
        assert!(scan_end(&[0x3f, 0xff, 0xd0, 0x3f, 0xff, 0xd9], 0, 0).is_err());
        assert!(scan_end(&[0x3f, 0xff, 0xd1, 0x3f, 0xff, 0xd9], 0, 1).is_err());
        assert_eq!(
            scan_end(&[0x3f, 0xff, 0xd0, 0x3f, 0xff, 0xd9], 0, 1).unwrap(),
            4
        );
        assert_eq!(scan_end(&[0xff, 0x00, 0xff, 0xff, 0xd9], 0, 0).unwrap(), 2);
        assert!(scan_end(&[0xff, 0xff, 0x00, 0xff, 0xd9], 0, 0).is_err());
    }

    #[test]
    fn malformed_jpeg_mutations_return_results() {
        for marker in [0xc0, 0xc2] {
            let valid = fixture(&[1, 2, 3], marker, None);
            for offset in 0..valid.len() {
                for value in [0, 1, 127, 255] {
                    let mut bytes = valid.clone();
                    bytes[offset] = value;
                    let _ = jpeg(bytes, 1, 1);
                }
            }
        }
    }

    #[test]
    fn jpeg_rejects_insufficient_entropy_for_dimensions() {
        let mut bytes = fixture(&[1, 2, 3], 0xc0, None);
        let frame = bytes.windows(2).position(|s| s == [0xff, 0xc0]).unwrap() + 4;
        bytes[frame + 2] = 16;
        bytes[frame + 4] = 16;
        assert!(jpeg(bytes, 16, 16).is_err());
    }

    #[test]
    fn jpeg_rejects_invalid_and_missing_tables() {
        let valid = fixture(&[1], 0xc0, None);
        for marker in [0xdb, 0xc4] {
            assert!(jpeg(with_segment(valid.clone(), marker, &[]), 1, 1).is_err());
            let mut bytes = valid.clone();
            let start = bytes.windows(2).position(|s| s == [0xff, marker]).unwrap();
            let size = usize::from(u16::from_be_bytes([bytes[start + 2], bytes[start + 3]])) + 2;
            bytes.drain(start..start + size);
            assert!(jpeg(bytes, 1, 1).is_err());
        }
        for (marker, offset, value) in [(0xdb, 1, 0), (0xc4, 1, 0), (0xc4, 1, 2), (0xc4, 17, 12)] {
            let mut bytes = valid.clone();
            let start = bytes.windows(2).position(|s| s == [0xff, marker]).unwrap() + 4;
            bytes[start + offset] = value;
            assert!(jpeg(bytes, 1, 1).is_err());
        }
    }
}
