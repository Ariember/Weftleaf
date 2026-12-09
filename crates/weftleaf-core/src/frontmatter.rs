//! Lossless surgical YAML frontmatter property editing.
//!
//! All edits compute exact UTF-8 byte ranges against the current Markdown buffer so the caller
//! can apply them directly through the editor's native undo/redo buffer (`replace_byte_range`),
//! leaving unknown frontmatter keys, comments, nested YAML blocks, UTF-8 BOM, LF/CRLF line
//! endings, and the entire document body byte-for-byte untouched.

use std::ops::Range;

use crate::model::LineEnding;

/// Maximum length (in Unicode scalar values) allowed for a single property key.
pub const MAX_PROPERTY_KEY_CHARS: usize = 128;

/// Typed value written into a YAML frontmatter property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotePropertyValue {
    Text(String),
    List(Vec<String>),
    Boolean(bool),
    Number(String),
}

/// How to apply a list property when the target key already exists in frontmatter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExistingPropertyAction {
    /// Append deduplicated items to an existing list property (default for lists).
    #[default]
    AppendList,
    /// Replace the existing property's value completely.
    Replace,
}

/// Coarse shape of an existing top-level YAML frontmatter property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingPropertyShape {
    Scalar,
    InlineList,
    BlockList,
    Nested,
    Empty,
}

/// Metadata describing an existing top-level frontmatter property matching a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingFrontmatterProperty {
    pub key: String,
    pub shape: ExistingPropertyShape,
    /// Parsed list items when `shape` is `InlineList` or `BlockList`.
    pub existing_items: Vec<String>,
}

/// Exact UTF-8 byte-range replacement that inserts or updates one frontmatter property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterEdit {
    pub range: Range<usize>,
    pub replacement: String,
    pub updated_existing: bool,
}

/// Validates and normalizes a YAML frontmatter property key.
pub fn validate_property_key(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("请输入属性名".to_string());
    }
    if key.chars().count() > MAX_PROPERTY_KEY_CHARS {
        return Err(format!("属性名长度不能超过 {MAX_PROPERTY_KEY_CHARS} 个字符"));
    }
    if key.starts_with('-') || key.starts_with('?') || key.starts_with('#') {
        return Err("属性名不能以 `-`、`?` 或 `#` 开头".to_string());
    }
    if key.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                ':' | '#' | '[' | ']' | '{' | '}' | ',' | '"' | '\'' | '\\' | '\n' | '\r'
            )
    }) {
        return Err("属性名不能包含冒号、引号、括号、逗号或换行符".to_string());
    }
    Ok(key.to_string())
}

/// Parses a user-entered list string separated by `,`, `，`, `;`, `；`, or newlines into clean
/// deduplicated list items. When `is_tags` is true, strips leading `#` characters.
pub fn parse_property_list_input(raw: &str, is_tags: bool) -> Vec<String> {
    let mut out = Vec::new();
    for segment in raw.split([',', '，', ';', '；', '\n', '\r']) {
        let trimmed = segment.trim();
        let cleaned = if is_tags {
            trimmed.trim_start_matches('#').trim()
        } else {
            trimmed
        };
        if cleaned.is_empty() {
            continue;
        }
        let duplicate = if is_tags {
            out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(cleaned))
        } else {
            out.iter().any(|existing| existing == cleaned)
        };
        if !duplicate {
            out.push(cleaned.to_string());
        }
    }
    out
}

/// Validates a numeric frontmatter property value (finite integer or decimal).
pub fn validate_property_number(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入有效的数字".to_string());
    }
    match trimmed.parse::<f64>() {
        Ok(num) if num.is_finite() => Ok(trimmed.to_string()),
        _ => Err("数字格式无效，请输入整数或小数（如 42 或 3.14）".to_string()),
    }
}

/// Formats a string scalar safely for YAML 1.2 without losing meaning on reload.
pub fn format_yaml_text_scalar(raw: &str) -> String {
    let single_line = raw.replace(['\r', '\n'], " ");
    let trimmed = single_line.trim();
    if trimmed.is_empty() {
        return "\"\"".to_string();
    }

    let needs_quotes = single_line != trimmed
        || trimmed.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`',
        ])
        || trimmed.contains(": ")
        || trimmed.contains(" #")
        || trimmed.ends_with(':')
        || trimmed.contains('\t')
        || trimmed.contains('"')
        || looks_like_yaml_non_string_keyword(trimmed);

    if needs_quotes {
        let escaped = single_line.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        single_line
    }
}

fn looks_like_yaml_non_string_keyword(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
    ) || s.parse::<f64>().is_ok()
}

/// Renders a single property entry as YAML lines using `\n` for UI preview.
pub fn format_property_yaml_preview(key: &str, value: &NotePropertyValue) -> String {
    render_property_block(key, value, "\n", "  ")
}

fn render_property_block(
    key: &str,
    value: &NotePropertyValue,
    eol: &str,
    list_indent: &str,
) -> String {
    match value {
        NotePropertyValue::Text(s) => format!("{key}: {}{eol}", format_yaml_text_scalar(s)),
        NotePropertyValue::Boolean(b) => format!("{key}: {}{eol}", if *b { "true" } else { "false" }),
        NotePropertyValue::Number(n) => format!("{key}: {}{eol}", n.trim()),
        NotePropertyValue::List(items) => {
            if items.is_empty() {
                format!("{key}: []{eol}")
            } else {
                let mut out = format!("{key}:{eol}");
                for item in items {
                    out.push_str(list_indent);
                    out.push_str("- ");
                    out.push_str(&format_yaml_text_scalar(item));
                    out.push_str(eol);
                }
                out
            }
        }
    }
}

/// Byte offsets of a valid leading YAML frontmatter block in `text`.
#[derive(Debug, Clone, Copy)]
struct FrontmatterBounds {
    /// Byte offset right after the opening `---\n` or `---\r\n` line.
    yaml_start: usize,
    /// Byte offset where the closing `---` or `...` line starts.
    closing_start: usize,
}

fn locate_frontmatter(text: &str) -> Option<FrontmatterBounds> {
    let bom_end = if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let rest = &text[bom_end..];
    let first_line_len = if rest.starts_with("---\r\n") {
        5
    } else if rest.starts_with("---\n") {
        4
    } else {
        return None;
    };

    let yaml_start = bom_end + first_line_len;
    let mut pos = yaml_start;
    while pos < text.len() {
        let slice = &text[pos..];
        let line_len = slice.find('\n').map(|i| i + 1).unwrap_or(slice.len());
        if line_len == 0 {
            break;
        }
        let line = slice[..line_len].trim_end_matches(['\r', '\n']);
        if line == "---" || line == "..." {
            return Some(FrontmatterBounds {
                yaml_start,
                closing_start: pos,
            });
        }
        pos += line_len;
    }
    None
}

#[derive(Debug, Clone)]
struct LocatedProperty {
    key: String,
    /// Byte range inside the full document covering this key line and all of its indented
    /// continuation lines (excluding trailing blank lines before the next top-level key).
    span: Range<usize>,
    shape: ExistingPropertyShape,
    existing_items: Vec<String>,
    /// Indentation prefix used by existing block list items (e.g. `"  "` or `""`).
    list_indent: String,
}

fn locate_property_in_frontmatter(
    text: &str,
    bounds: FrontmatterBounds,
    target_key: &str,
) -> Option<LocatedProperty> {
    let mut pos = bounds.yaml_start;
    while pos < bounds.closing_start {
        let line_start = pos;
        let slice = &text[pos..bounds.closing_start];
        let line_len = slice.find('\n').map(|i| i + 1).unwrap_or(slice.len());
        if line_len == 0 {
            break;
        }
        let line_end = pos + line_len;
        let raw_line = slice[..line_len].trim_end_matches(['\r', '\n']);
        pos = line_end;

        if raw_line.is_empty()
            || raw_line.starts_with([' ', '\t'])
            || raw_line.trim_start().starts_with('#')
        {
            continue;
        }

        let Some((k_raw, v_raw)) = raw_line.split_once(':') else {
            continue;
        };
        let key = k_raw.trim();
        if !key.eq_ignore_ascii_case(target_key) {
            continue;
        }

        let val = v_raw.trim();
        let is_tags = matches!(key.to_ascii_lowercase().as_str(), "tags" | "tag");

        // Scan any continuation lines belonging to this key (indented lines or block list items).
        let mut block_end = line_end;
        let mut scan = line_end;
        let mut block_items = Vec::new();
        let mut detected_indent: Option<String> = None;
        let mut saw_nested = false;

        while scan < bounds.closing_start {
            let cont_slice = &text[scan..bounds.closing_start];
            let cont_len = cont_slice
                .find('\n')
                .map(|i| i + 1)
                .unwrap_or(cont_slice.len());
            if cont_len == 0 {
                break;
            }
            let cont_raw = cont_slice[..cont_len].trim_end_matches(['\r', '\n']);
            let cont_trimmed = cont_raw.trim();

            if cont_trimmed.is_empty() {
                // Tentatively advance past blank lines; only absorb them into `block_end` if a
                // real continuation line follows.
                scan += cont_len;
                continue;
            }

            let is_indented = cont_raw.starts_with([' ', '\t']);
            let is_top_level_seq_item =
                val.is_empty() && (cont_raw.starts_with("- ") || cont_raw == "-");

            if !is_indented && !is_top_level_seq_item {
                break;
            }

            if let Some(item_raw) = cont_trimmed.strip_prefix("- ") {
                if detected_indent.is_none() {
                    let indent_len = cont_raw.len() - cont_raw.trim_start().len();
                    detected_indent = Some(cont_raw[..indent_len].to_string());
                }
                let unquoted = unquote_yaml_scalar(item_raw.trim());
                let cleaned = if is_tags {
                    unquoted.trim_start_matches('#').to_string()
                } else {
                    unquoted
                };
                if !cleaned.is_empty() {
                    block_items.push(cleaned);
                }
            } else if !cont_trimmed.starts_with('#') {
                saw_nested = true;
            }

            scan += cont_len;
            block_end = scan;
        }

        let (shape, existing_items) = if !val.is_empty() {
            if val.starts_with('[') && val.ends_with(']') {
                let items = parse_yaml_inline_list(val, is_tags);
                (ExistingPropertyShape::InlineList, items)
            } else if matches!(
                key.to_ascii_lowercase().as_str(),
                "tags" | "tag" | "aliases" | "alias"
            ) {
                let items = parse_yaml_inline_list(val, is_tags);
                (ExistingPropertyShape::InlineList, items)
            } else {
                (ExistingPropertyShape::Scalar, Vec::new())
            }
        } else if !block_items.is_empty() {
            (ExistingPropertyShape::BlockList, block_items)
        } else if saw_nested {
            (ExistingPropertyShape::Nested, Vec::new())
        } else {
            (ExistingPropertyShape::Empty, Vec::new())
        };

        return Some(LocatedProperty {
            key: key.to_string(),
            span: line_start..block_end,
            shape,
            existing_items,
            list_indent: detected_indent.unwrap_or_else(|| "  ".to_string()),
        });
    }
    None
}

/// Inspects `text` to see whether a top-level YAML frontmatter property matching `key`
/// (case-insensitively) already exists.
pub fn find_existing_frontmatter_property(
    text: &str,
    key: &str,
) -> Option<ExistingFrontmatterProperty> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bounds = locate_frontmatter(text)?;
    let located = locate_property_in_frontmatter(text, bounds, trimmed)?;
    Some(ExistingFrontmatterProperty {
        key: located.key,
        shape: located.shape,
        existing_items: located.existing_items,
    })
}

/// Computes a surgical UTF-8 byte-range edit that inserts or updates one YAML frontmatter
/// property in `text`.
///
/// Guarantees:
/// - Preserves leading UTF-8 BOM if present in `text`.
/// - Preserves existing line endings (`CRLF` vs `LF`), falling back to `default_eol` when `text`
///   has no newlines yet.
/// - Preserves existing frontmatter keys, comments, nested YAML blocks, closing delimiter
///   (`---` or `...`), and the entire Markdown body byte-for-byte.
pub fn plan_upsert_frontmatter_property(
    text: &str,
    raw_key: &str,
    value: &NotePropertyValue,
    list_action: ExistingPropertyAction,
    default_eol: LineEnding,
) -> Result<FrontmatterEdit, String> {
    let key = validate_property_key(raw_key)?;

    // Validate value payload up front.
    let normalized_value = match value {
        NotePropertyValue::Text(s) => NotePropertyValue::Text(s.clone()),
        NotePropertyValue::Boolean(b) => NotePropertyValue::Boolean(*b),
        NotePropertyValue::Number(raw) => {
            NotePropertyValue::Number(validate_property_number(raw)?)
        }
        NotePropertyValue::List(items) => {
            let is_tags = matches!(key.to_ascii_lowercase().as_str(), "tags" | "tag");
            let mut cleaned = Vec::new();
            for item in items {
                let s = if is_tags {
                    item.trim().trim_start_matches('#').trim()
                } else {
                    item.trim()
                };
                if s.is_empty() {
                    continue;
                }
                let dup = if is_tags {
                    cleaned.iter().any(|e: &String| e.eq_ignore_ascii_case(s))
                } else {
                    cleaned.iter().any(|e| e == s)
                };
                if !dup {
                    cleaned.push(s.to_string());
                }
            }
            if cleaned.is_empty() {
                return Err("请至少输入一个列表项（多项可用逗号分隔）".to_string());
            }
            NotePropertyValue::List(cleaned)
        }
    };

    let eol = detect_eol(text, default_eol);

    if let Some(bounds) = locate_frontmatter(text) {
        if let Some(existing) = locate_property_in_frontmatter(text, bounds, &key) {
            // Preserve the exact existing key casing when updating an existing entry.
            let target_key = existing.key.as_str();
            if let NotePropertyValue::List(new_items) = &normalized_value
                && list_action == ExistingPropertyAction::AppendList
            {
                let is_tags = matches!(target_key.to_ascii_lowercase().as_str(), "tags" | "tag");
                match existing.shape {
                    ExistingPropertyShape::BlockList => {
                        let to_append: Vec<&String> = new_items
                            .iter()
                            .filter(|item| !contains_item(&existing.existing_items, item, is_tags))
                            .collect();
                        if to_append.is_empty() {
                            return Ok(FrontmatterEdit {
                                range: existing.span.end..existing.span.end,
                                replacement: String::new(),
                                updated_existing: true,
                            });
                        }
                        let mut insertion = String::new();
                        let needs_leading_eol = existing.span.end > bounds.yaml_start
                            && !text[..existing.span.end].ends_with('\n');
                        if needs_leading_eol {
                            insertion.push_str(eol);
                        }
                        for item in to_append {
                            insertion.push_str(&existing.list_indent);
                            insertion.push_str("- ");
                            insertion.push_str(&format_yaml_text_scalar(item));
                            insertion.push_str(eol);
                        }
                        return Ok(FrontmatterEdit {
                            range: existing.span.end..existing.span.end,
                            replacement: insertion,
                            updated_existing: true,
                        });
                    }
                    ExistingPropertyShape::InlineList => {
                        let mut merged = existing.existing_items.clone();
                        for item in new_items {
                            if !contains_item(&merged, item, is_tags) {
                                merged.push(item.clone());
                            }
                        }
                        let formatted_items: Vec<String> = merged
                            .iter()
                            .map(|item| format_yaml_text_scalar(item))
                            .collect();
                        let replacement =
                            format!("{target_key}: [{}]{eol}", formatted_items.join(", "));
                        return Ok(FrontmatterEdit {
                            range: existing.span,
                            replacement,
                            updated_existing: true,
                        });
                    }
                    ExistingPropertyShape::Empty => {
                        let replacement = render_property_block(
                            target_key,
                            &normalized_value,
                            eol,
                            &existing.list_indent,
                        );
                        return Ok(FrontmatterEdit {
                            range: existing.span,
                            replacement,
                            updated_existing: true,
                        });
                    }
                    ExistingPropertyShape::Scalar | ExistingPropertyShape::Nested => {
                        // Fall through to replace.
                    }
                }
            }

            let replacement =
                render_property_block(target_key, &normalized_value, eol, &existing.list_indent);
            return Ok(FrontmatterEdit {
                range: existing.span,
                replacement,
                updated_existing: true,
            });
        }

        // Insert new property cleanly right before the closing `---` / `...` delimiter.
        let mut insertion = String::new();
        if bounds.closing_start > bounds.yaml_start
            && !text[..bounds.closing_start].ends_with('\n')
        {
            insertion.push_str(eol);
        }
        insertion.push_str(&render_property_block(&key, &normalized_value, eol, "  "));
        return Ok(FrontmatterEdit {
            range: bounds.closing_start..bounds.closing_start,
            replacement: insertion,
            updated_existing: false,
        });
    }

    // No existing frontmatter: prepend a fresh frontmatter block right after any UTF-8 BOM.
    let bom_end = if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let rest = &text[bom_end..];
    let mut block = String::new();
    block.push_str("---");
    block.push_str(eol);
    block.push_str(&render_property_block(&key, &normalized_value, eol, "  "));
    block.push_str("---");
    block.push_str(eol);
    if !rest.is_empty() && !rest.starts_with('\n') && !rest.starts_with("\r\n") {
        block.push_str(eol);
    }

    Ok(FrontmatterEdit {
        range: bom_end..bom_end,
        replacement: block,
        updated_existing: false,
    })
}

fn detect_eol(text: &str, default_eol: LineEnding) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else if text.contains('\n') {
        "\n"
    } else {
        match default_eol {
            LineEnding::Crlf => "\r\n",
            LineEnding::Lf | LineEnding::Mixed | LineEnding::None => "\n",
        }
    }
}

fn contains_item(existing: &[String], candidate: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        existing.iter().any(|e| e.eq_ignore_ascii_case(candidate))
    } else {
        existing.iter().any(|e| e == candidate)
    }
}

fn unquote_yaml_scalar(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn parse_yaml_inline_list(raw: &str, is_tags: bool) -> Vec<String> {
    let trimmed = raw.trim();
    let is_bracketed = trimmed.starts_with('[') && trimmed.ends_with(']');
    let inner = if is_bracketed {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };

    let raw_items: Vec<String> = if is_bracketed || inner.contains(',') {
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for ch in inner.chars() {
            match quote {
                Some(q) if ch == q => {
                    quote = None;
                    cur.push(ch);
                }
                Some(_) => cur.push(ch),
                None if ch == '"' || ch == '\'' => {
                    quote = Some(ch);
                    cur.push(ch);
                }
                None if ch == ',' => {
                    let val = unquote_yaml_scalar(&cur);
                    if !val.is_empty() {
                        items.push(val);
                    }
                    cur.clear();
                }
                None => cur.push(ch),
            }
        }
        let tail = unquote_yaml_scalar(&cur);
        if !tail.is_empty() {
            items.push(tail);
        }
        items
    } else {
        inner
            .split_whitespace()
            .map(unquote_yaml_scalar)
            .filter(|s| !s.is_empty())
            .collect()
    };

    raw_items
        .into_iter()
        .map(|item| {
            if is_tags {
                item.trim_start_matches('#').to_string()
            } else {
                item
            }
        })
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_edit(doc: &str, edit: &FrontmatterEdit) -> String {
        let mut out = String::with_capacity(doc.len() + edit.replacement.len());
        out.push_str(&doc[..edit.range.start]);
        out.push_str(&edit.replacement);
        out.push_str(&doc[edit.range.end..]);
        out
    }

    #[test]
    fn prepends_frontmatter_to_empty_and_non_empty_documents() {
        let edit_empty = plan_upsert_frontmatter_property(
            "",
            "author",
            &NotePropertyValue::Text("张三".to_string()),
            ExistingPropertyAction::AppendList,
            LineEnding::Lf,
        )
        .expect("empty doc edit");
        assert!(!edit_empty.updated_existing);
        assert_eq!(apply_edit("", &edit_empty), "---\nauthor: 张三\n---\n");

        let body = "# 标题\n\n正文内容\n";
        let edit_body = plan_upsert_frontmatter_property(
            body,
            "tags",
            &NotePropertyValue::List(vec!["#Rust".to_string(), "GPUI".to_string()]),
            ExistingPropertyAction::AppendList,
            LineEnding::Lf,
        )
        .expect("non-empty doc edit");
        assert_eq!(edit_body.range, 0..0);
        let result = apply_edit(body, &edit_body);
        assert_eq!(
            result,
            "---\ntags:\n  - Rust\n  - GPUI\n---\n\n# 标题\n\n正文内容\n"
        );
    }

    #[test]
    fn preserves_utf8_bom_and_crlf_line_endings() {
        let doc = "\u{feff}# 笔记\r\n内容\r\n";
        let edit = plan_upsert_frontmatter_property(
            doc,
            "status",
            &NotePropertyValue::Text("草稿".to_string()),
            ExistingPropertyAction::AppendList,
            LineEnding::Lf,
        )
        .expect("bom crlf edit");
        assert_eq!(edit.range, 3..3);
        let result = apply_edit(doc, &edit);
        assert_eq!(
            result,
            "\u{feff}---\r\nstatus: 草稿\r\n---\r\n\r\n# 笔记\r\n内容\r\n"
        );
    }

    #[test]
    fn appends_new_property_preserving_comments_unknown_keys_and_dot_closer() {
        let doc = "---\n# keep comment\ncustom:\n  nested: true\ntags:\n  - 已有\n...\n\n正文原样\n";
        let edit = plan_upsert_frontmatter_property(
            doc,
            "rating",
            &NotePropertyValue::Number("4.5".to_string()),
            ExistingPropertyAction::AppendList,
            LineEnding::Lf,
        )
        .expect("append new key");
        assert!(!edit.updated_existing);
        assert!(edit.range.is_empty());
        let result = apply_edit(doc, &edit);
        assert_eq!(
            result,
            "---\n# keep comment\ncustom:\n  nested: true\ntags:\n  - 已有\nrating: 4.5\n...\n\n正文原样\n"
        );
    }

    #[test]
    fn appends_deduplicated_items_to_existing_block_and_inline_lists() {
        let block_doc = "---\ntags:\n  - Rust\n  - Notes\nauthor: Alice\n---\nBody\n";
        let edit = plan_upsert_frontmatter_property(
            block_doc,
            "TAGS",
            &NotePropertyValue::List(vec!["rust".to_string(), "GPUI".to_string()]),
            ExistingPropertyAction::AppendList,
            LineEnding::Lf,
        )
        .expect("append block list");
        assert!(edit.updated_existing);
        assert!(edit.range.is_empty());
        let result = apply_edit(block_doc, &edit);
        assert_eq!(
            result,
            "---\ntags:\n  - Rust\n  - Notes\n  - GPUI\nauthor: Alice\n---\nBody\n"
        );

        let inline_doc = "---\naliases: [笺织, Weftleaf]\n---\nBody\n";
        let edit_inline = plan_upsert_frontmatter_property(
            inline_doc,
            "aliases",
            &NotePropertyValue::List(vec!["Weftleaf".to_string(), "笔记工具".to_string()]),
            ExistingPropertyAction::AppendList,
            LineEnding::Lf,
        )
        .expect("append inline list");
        assert!(edit_inline.updated_existing);
        assert_eq!(
            apply_edit(inline_doc, &edit_inline),
            "---\naliases: [笺织, Weftleaf, 笔记工具]\n---\nBody\n"
        );
    }

    #[test]
    fn replaces_existing_scalar_or_list_without_touching_neighbors() {
        let doc = "---\ntitle: 旧标题\nstatus: draft\npublished: false\n---\n正文\n";
        let edit = plan_upsert_frontmatter_property(
            doc,
            "published",
            &NotePropertyValue::Boolean(true),
            ExistingPropertyAction::Replace,
            LineEnding::Lf,
        )
        .expect("replace bool");
        assert!(edit.updated_existing);
        assert_eq!(
            apply_edit(doc, &edit),
            "---\ntitle: 旧标题\nstatus: draft\npublished: true\n---\n正文\n"
        );
    }

    #[test]
    fn quotes_yaml_special_text_values_and_validates_keys_and_numbers() {
        assert_eq!(format_yaml_text_scalar("hello: world"), "\"hello: world\"");
        assert_eq!(format_yaml_text_scalar("true"), "\"true\"");
        assert_eq!(format_yaml_text_scalar("123"), "\"123\"");
        assert_eq!(format_yaml_text_scalar("#heading"), "\"#heading\"");
        assert_eq!(format_yaml_text_scalar("普通文本"), "普通文本");

        assert!(validate_property_key("tags").is_ok());
        assert!(validate_property_key("分类").is_ok());
        assert!(validate_property_key("").is_err());
        assert!(validate_property_key("a:b").is_err());
        assert!(validate_property_key("-bad").is_err());

        assert_eq!(validate_property_number(" 3.14 ").unwrap(), "3.14");
        assert!(validate_property_number("NaN").is_err());
        assert!(validate_property_number("abc").is_err());

        assert_eq!(
            parse_property_list_input("#Rust， GPUI; #rust, 笔记", true),
            vec!["Rust", "GPUI", "笔记"]
        );
    }

    #[test]
    fn detects_existing_property_metadata() {
        let doc = "---\ntags:\n  - a\n  - b\nstatus: done\nmeta:\n  x: 1\n---\n";
        let tags = find_existing_frontmatter_property(doc, "TAGS").expect("tags found");
        assert_eq!(tags.key, "tags");
        assert_eq!(tags.shape, ExistingPropertyShape::BlockList);
        assert_eq!(tags.existing_items, vec!["a", "b"]);

        let status = find_existing_frontmatter_property(doc, "status").expect("status found");
        assert_eq!(status.shape, ExistingPropertyShape::Scalar);

        let meta = find_existing_frontmatter_property(doc, "meta").expect("meta found");
        assert_eq!(meta.shape, ExistingPropertyShape::Nested);

        assert!(find_existing_frontmatter_property(doc, "missing").is_none());
    }
}
