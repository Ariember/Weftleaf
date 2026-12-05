use crate::document::DocumentReadMode;
use crate::error::{CoreError, ErrorCode};
use crate::model::{LineEnding, TextEncodingInfo};

/// Default interactive editing budget (spec section 9.4: 2 MiB).
pub const FULL_INTERACTIVE_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Default max single-line character count before degraded notice (spec section 9.4: 20,000 chars).
pub const FULL_INTERACTIVE_MAX_LINE_CHARS: usize = 20_000;
/// Hard ceiling for S1 editor loading (spec section 9.4: 10 MiB).
pub const READ_ONLY_HARD_MAX_BYTES: u64 = 10 * 1024 * 1024;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    /// Editor-facing UTF-8 text without BOM, with `\r\n` mapped to `\n`.
    pub editor_text: String,
    pub encoding: TextEncodingInfo,
    pub read_mode: DocumentReadMode,
    pub degraded_notice: Option<String>,
}

/// Checks the encoded document size against the editor's hard loading limit.
pub fn validate_document_size(size_bytes: u64) -> Result<(), CoreError> {
    if size_bytes > READ_ONLY_HARD_MAX_BYTES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!(
                "file size ({size_bytes} bytes) exceeds S1 limit ({READ_ONLY_HARD_MAX_BYTES} bytes); open with an external editor"
            ),
        ));
    }
    Ok(())
}

/// Strictly validates UTF-8, detects BOM and line endings, and applies size/long-line degradation rules.
pub fn decode_utf8_document(bytes: &[u8]) -> Result<DecodedText, CoreError> {
    let size_bytes = bytes.len() as u64;
    validate_document_size(size_bytes)?;

    let (has_utf8_bom, body_bytes) = if let Some(rest) = bytes.strip_prefix(UTF8_BOM) {
        (true, rest)
    } else {
        (false, bytes)
    };

    let raw_str = std::str::from_utf8(body_bytes).map_err(|err| {
        CoreError::new(
            ErrorCode::UnsupportedEncoding,
            format!(
                "file is not valid UTF-8 (invalid byte at offset {}); Weftleaf refuses lossy overwrite",
                err.valid_up_to()
            ),
        )
    })?;

    let (line_ending, trailing_newline) = inspect_line_endings(raw_str);
    let editor_text = match line_ending {
        LineEnding::Crlf | LineEnding::Mixed => raw_str.replace("\r\n", "\n"),
        LineEnding::Lf | LineEnding::None => raw_str.to_string(),
    };

    let max_line_chars = editor_text
        .split('\n')
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);

    let mut degraded_reasons = Vec::new();
    if size_bytes > FULL_INTERACTIVE_MAX_BYTES {
        degraded_reasons.push(format!(
            "文件大小 {:.2} MiB 超过 2 MiB 完整交互阈值",
            size_bytes as f64 / (1024.0 * 1024.0)
        ));
    }
    if max_line_chars > FULL_INTERACTIVE_MAX_LINE_CHARS {
        degraded_reasons.push(format!(
            "单行长度 {max_line_chars} 字符超过 {FULL_INTERACTIVE_MAX_LINE_CHARS} 字符阈值"
        ));
    }

    let read_mode = if size_bytes > FULL_INTERACTIVE_MAX_BYTES {
        DocumentReadMode::ReadOnlyLargeFile {
            size_bytes,
            reason: degraded_reasons.join("；"),
        }
    } else if line_ending == LineEnding::Mixed {
        DocumentReadMode::ReadOnlyMixedLineEndings {
            reason: "检测到混合换行符（LF/CRLF），默认只读保护以避免静默全文件改写；可显式选择转换后保存".to_string(),
        }
    } else {
        DocumentReadMode::Editable
    };

    let degraded_notice = if degraded_reasons.is_empty() {
        None
    } else {
        Some(format!("降级模式：{}", degraded_reasons.join("；")))
    };

    Ok(DecodedText {
        editor_text,
        encoding: TextEncodingInfo {
            has_utf8_bom,
            line_ending,
            trailing_newline,
        },
        read_mode,
        degraded_notice,
    })
}

/// Encodes editor LF text back into raw UTF-8 bytes preserving BOM and original LF/CRLF style.
/// Refuses silent conversion of mixed line endings unless `line_ending_override` is explicitly given.
pub fn encode_utf8_document(
    editor_text: &str,
    encoding: TextEncodingInfo,
    line_ending_override: Option<LineEnding>,
) -> Result<Vec<u8>, CoreError> {
    let target_eol = match (encoding.line_ending, line_ending_override) {
        (_, Some(LineEnding::Lf)) => LineEnding::Lf,
        (_, Some(LineEnding::Crlf)) => LineEnding::Crlf,
        (_, Some(LineEnding::Mixed | LineEnding::None)) => {
            return Err(CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "explicit line_ending_override must be Lf or Crlf",
            ));
        }
        (LineEnding::Mixed, None) => {
            return Err(CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "file has mixed line endings; specify explicit LF or CRLF conversion before saving",
            ));
        }
        (LineEnding::Crlf, None) => LineEnding::Crlf,
        (LineEnding::Lf | LineEnding::None, None) => LineEnding::Lf,
    };

    let normalized_lf = if editor_text.contains("\r\n") {
        editor_text.replace("\r\n", "\n")
    } else {
        editor_text.to_string()
    };

    let converted = match target_eol {
        LineEnding::Crlf => normalized_lf.replace('\n', "\r\n"),
        LineEnding::Lf | LineEnding::None | LineEnding::Mixed => normalized_lf,
    };

    let mut out = Vec::with_capacity(converted.len() + if encoding.has_utf8_bom { 3 } else { 0 });
    if encoding.has_utf8_bom {
        out.extend_from_slice(UTF8_BOM);
    }
    out.extend_from_slice(converted.as_bytes());
    Ok(out)
}

fn inspect_line_endings(text: &str) -> (LineEnding, bool) {
    let bytes = text.as_bytes();
    let mut saw_crlf = false;
    let mut saw_lf = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                saw_crlf = true;
            } else {
                saw_lf = true;
            }
        }
        i += 1;
    }

    let line_ending = match (saw_lf, saw_crlf) {
        (false, false) => LineEnding::None,
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::Crlf,
        (true, true) => LineEnding::Mixed,
    };
    let trailing_newline = text.ends_with('\n');
    (line_ending, trailing_newline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_size_limit_includes_the_boundary() {
        assert!(validate_document_size(READ_ONLY_HARD_MAX_BYTES).is_ok());
        assert_eq!(
            validate_document_size(READ_ONLY_HARD_MAX_BYTES + 1)
                .unwrap_err()
                .code,
            ErrorCode::TooLarge
        );
    }

    #[test]
    fn preserves_utf8_bom_and_crlf_byte_for_byte() {
        let original = b"\xEF\xBB\xBF# \xE7\xAC\xBA\xE7\xBB\x87\r\nLine 2\r\n";
        let decoded = decode_utf8_document(original).unwrap();
        assert!(decoded.encoding.has_utf8_bom);
        assert_eq!(decoded.encoding.line_ending, LineEnding::Crlf);
        assert!(decoded.encoding.trailing_newline);
        assert_eq!(decoded.read_mode, DocumentReadMode::Editable);

        let reencoded = encode_utf8_document(&decoded.editor_text, decoded.encoding, None).unwrap();
        assert_eq!(reencoded.as_slice(), original);
    }

    #[test]
    fn preserves_lf_without_trailing_newline() {
        let original = b"first line\nsecond line";
        let decoded = decode_utf8_document(original).unwrap();
        assert!(!decoded.encoding.has_utf8_bom);
        assert_eq!(decoded.encoding.line_ending, LineEnding::Lf);
        assert!(!decoded.encoding.trailing_newline);
        let reencoded = encode_utf8_document(&decoded.editor_text, decoded.encoding, None).unwrap();
        assert_eq!(reencoded.as_slice(), original);
    }

    #[test]
    fn mixed_line_endings_default_readonly_and_block_silent_rewrite() {
        let original = b"one\r\ntwo\nthree\r\n";
        let decoded = decode_utf8_document(original).unwrap();
        assert_eq!(decoded.encoding.line_ending, LineEnding::Mixed);
        assert!(matches!(
            decoded.read_mode,
            DocumentReadMode::ReadOnlyMixedLineEndings { .. }
        ));

        let err = encode_utf8_document(&decoded.editor_text, decoded.encoding, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedEncoding);

        let explicit =
            encode_utf8_document(&decoded.editor_text, decoded.encoding, Some(LineEnding::Lf))
                .unwrap();
        assert_eq!(explicit, b"one\ntwo\nthree\n");
    }

    #[test]
    fn rejects_invalid_utf8_without_lossy_replacement() {
        let gbk_bytes = b"\xB0\xAE\xC7\xE9";
        let err = decode_utf8_document(gbk_bytes).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedEncoding);
    }

    #[test]
    fn flags_long_lines_with_degraded_notice() {
        let long_line = "a".repeat(FULL_INTERACTIVE_MAX_LINE_CHARS + 10);
        let decoded = decode_utf8_document(long_line.as_bytes()).unwrap();
        assert!(decoded.degraded_notice.is_some());
    }
}
