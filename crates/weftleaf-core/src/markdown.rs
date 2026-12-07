//! Canonical read-only Markdown structural & preview parser built on `pulldown-cmark`
//! (`into_offset_iter`) plus Weftleaf extensions: YAML frontmatter (read-only),
//! `[[wikilink]]`, `![[embed]]`, and inline `#tag` extraction (spec sections 10.1, 10.2, 12.3).
//!
//! IMPORTANT: Markdown source text is the single editing truth; this module is strictly
//! read-only and NEVER rewrites or reformats source documents.

use std::collections::HashSet;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::index::{ExtractedLink, HeadingEntry, LinkKind, SourceRange};

/// Maximum byte size for a single code-block search chunk before line-boundary excerpting (spec section 12.3).
const MAX_CODE_CHUNK_BYTES: usize = 4096;
/// Maximum byte size for non-code semantic chunks.
const MAX_TEXT_CHUNK_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterSummary {
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub entries: Vec<(String, String)>,
    pub unknown_key_count: usize,
    pub range: SourceRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedLinkContext {
    pub link: ExtractedLink,
    pub heading_path: Vec<String>,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkKind {
    Heading,
    Paragraph,
    CodeBlock,
    List,
    BlockQuote,
    Table,
    Frontmatter,
    RawHtml,
}

impl ChunkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::Paragraph => "paragraph",
            Self::CodeBlock => "code_block",
            Self::List => "list",
            Self::BlockQuote => "blockquote",
            Self::Table => "table",
            Self::Frontmatter => "frontmatter",
            Self::RawHtml => "raw_html",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownChunk {
    pub kind: ChunkKind,
    pub heading_path: Vec<String>,
    pub range: SourceRange,
    pub raw_text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewInline {
    Text(String),
    Strong(Vec<PreviewInline>),
    Emphasis(Vec<PreviewInline>),
    Strikethrough(Vec<PreviewInline>),
    InlineCode(String),
    Link {
        url: String,
        title: String,
        inlines: Vec<PreviewInline>,
        is_external: bool,
        range: SourceRange,
    },
    Image {
        url: String,
        alt: String,
        is_remote: bool,
        range: SourceRange,
    },
    WikiLink {
        raw_target: String,
        target_path: String,
        target_heading: Option<String>,
        display: String,
        range: SourceRange,
    },
    WikiEmbed {
        raw_target: String,
        target_path: String,
        alt: Option<String>,
        range: SourceRange,
    },
    Tag(String),
    SoftBreak,
    HardBreak,
    RawHtml(String),
    UnsupportedInline {
        label: String,
        raw: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewListItem {
    pub task_checked: Option<bool>,
    pub blocks: Vec<PreviewBlock>,
    pub range: SourceRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewBlock {
    Heading {
        level: u8,
        text: String,
        inlines: Vec<PreviewInline>,
        range: SourceRange,
    },
    Paragraph {
        inlines: Vec<PreviewInline>,
        range: SourceRange,
    },
    CodeBlock {
        language: Option<String>,
        code: String,
        unsupported_notice: Option<String>,
        range: SourceRange,
    },
    BlockQuote {
        blocks: Vec<PreviewBlock>,
        range: SourceRange,
    },
    List {
        ordered_start: Option<u64>,
        items: Vec<PreviewListItem>,
        range: SourceRange,
    },
    Table {
        headers: Vec<Vec<PreviewInline>>,
        rows: Vec<Vec<Vec<PreviewInline>>>,
        range: SourceRange,
    },
    ThematicBreak {
        range: SourceRange,
    },
    RawHtml {
        raw: String,
        range: SourceRange,
    },
    UnsupportedBlock {
        label: String,
        raw: String,
        range: SourceRange,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewDocument {
    pub frontmatter: Option<FrontmatterSummary>,
    pub blocks: Vec<PreviewBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMarkdown {
    pub inferred_title: Option<String>,
    pub frontmatter: Option<FrontmatterSummary>,
    pub headings: Vec<HeadingEntry>,
    pub tags: Vec<String>,
    pub links: Vec<ExtractedLinkContext>,
    pub chunks: Vec<MarkdownChunk>,
    pub preview: PreviewDocument,
}

/// Parses raw UTF-8 file bytes (handling optional UTF-8 BOM while preserving exact raw byte ranges).
pub fn parse_markdown_bytes(raw_bytes: &[u8]) -> Result<ParsedMarkdown, std::str::Utf8Error> {
    let (byte_base, body_bytes) = if let Some(rest) = raw_bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (3usize, rest)
    } else {
        (0usize, raw_bytes)
    };
    let text = std::str::from_utf8(body_bytes)?;
    Ok(parse_markdown_with_base(text, byte_base))
}

/// Parses a UTF-8 Markdown string (e.g. editor buffer text with `byte_base = 0`).
pub fn parse_markdown(text: &str) -> ParsedMarkdown {
    parse_markdown_with_base(text, 0)
}

/// Parses a UTF-8 Markdown string with an optional leading byte offset (such as 3 for UTF-8 BOM).
pub fn parse_markdown_with_base(text: &str, byte_base: usize) -> ParsedMarkdown {
    let line_index = LineIndex::new(text);

    let (frontmatter, body_start_byte) = extract_frontmatter(text, byte_base, &line_index);
    let body = &text[body_start_byte..];

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_FOOTNOTES);
    opts.insert(Options::ENABLE_MATH);

    let mut headings: Vec<HeadingEntry> = Vec::new();
    let mut heading_stack: Vec<(u8, String)> = Vec::new();
    let mut tags: Vec<String> = Vec::new();
    let mut seen_tags: HashSet<String> = HashSet::new();
    let mut links: Vec<ExtractedLinkContext> = Vec::new();
    let mut chunks: Vec<MarkdownChunk> = Vec::new();

    if let Some(fm) = &frontmatter {
        for tag in &fm.tags {
            push_unique_tag(tag, &mut tags, &mut seen_tags);
        }
        if let Some(title) = &fm.title
            && !title.trim().is_empty()
        {
            chunks.push(MarkdownChunk {
                kind: ChunkKind::Frontmatter,
                heading_path: Vec::new(),
                range: fm.range,
                raw_text: format!("title: {title}"),
                truncated: false,
            });
        }
    }

    let mut builder = PreviewBuilder::new(
        text,
        body_start_byte,
        byte_base,
        &line_index,
        &mut headings,
        &mut heading_stack,
        &mut tags,
        &mut seen_tags,
        &mut links,
        &mut chunks,
    );

    let prepared = crate::cjk_emphasis::CjkEmphasisPrepared::prepare(body);
    let parser = Parser::new_ext(prepared.as_str(), opts).into_offset_iter();
    for (event, rel_range) in parser {
        let Some(event) = prepared.strip_event(event) else {
            continue;
        };
        let abs_start = body_start_byte + prepared.map_offset(rel_range.start);
        let abs_end = body_start_byte + prepared.map_offset(rel_range.end);
        builder.handle_event(event, abs_start, abs_end);
    }

    let blocks = builder.finish();

    let inferred_title = frontmatter
        .as_ref()
        .and_then(|fm| fm.title.clone())
        .or_else(|| {
            headings
                .iter()
                .find(|h| h.level == 1)
                .or_else(|| headings.first())
                .map(|h| h.text.clone())
        });

    ParsedMarkdown {
        inferred_title,
        frontmatter: frontmatter.clone(),
        headings,
        tags,
        links,
        chunks,
        preview: PreviewDocument {
            frontmatter,
            blocks,
        },
    }
}

/// Extracts the plain text of the document's primary H1 heading (`# Title`), skipping any
/// leading UTF-8 BOM, YAML frontmatter, and code blocks. Returns `None` if the document has
/// no non-empty level-1 heading.
pub fn extract_primary_heading(markdown: &str) -> Option<String> {
    let stripped = markdown.strip_prefix('\u{FEFF}').unwrap_or(markdown);
    let line_index = LineIndex::new(stripped);
    let (_, body_offset) = extract_frontmatter(stripped, 0, &line_index);
    let body = &stripped[body_offset..];

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);

    let prepared = crate::cjk_emphasis::CjkEmphasisPrepared::prepare(body);
    let mut in_h1 = false;
    let mut text = String::new();
    for event in Parser::new_ext(prepared.as_str(), opts) {
        let Some(event) = prepared.strip_event(event) else {
            continue;
        };
        match event {
            Event::Start(Tag::Heading {
                level: HeadingLevel::H1,
                ..
            }) => {
                in_h1 = true;
                text.clear();
            }
            Event::End(TagEnd::Heading(HeadingLevel::H1)) if in_h1 => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
                in_h1 = false;
            }
            Event::Text(t) | Event::Code(t) if in_h1 => {
                text.push_str(&t);
            }
            Event::SoftBreak | Event::HardBreak if in_h1 => {
                text.push(' ');
            }
            _ => {}
        }
    }
    None
}

/// Replaces the document's primary H1 heading (`# Title` or Setext `Title\n===`) with `# {new_title}`,
/// skipping any leading UTF-8 BOM, YAML frontmatter, and code blocks.
///
/// Preserves the BOM, frontmatter, and every other byte of the document untouched. Returns `None`
/// if `new_title` is blank or if the document contains no non-empty level-1 heading.
pub fn replace_primary_heading(markdown: &str, new_title: &str) -> Option<String> {
    let clean_title: String = new_title
        .trim()
        .chars()
        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
        .collect();
    let clean_title = clean_title.trim();
    if clean_title.is_empty() {
        return None;
    }

    let bom_len = if markdown.starts_with('\u{FEFF}') {
        '\u{FEFF}'.len_utf8()
    } else {
        0
    };
    let stripped = &markdown[bom_len..];
    let line_index = LineIndex::new(stripped);
    let (_, body_offset) = extract_frontmatter(stripped, 0, &line_index);
    let body = &stripped[body_offset..];

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);

    let mut in_h1 = false;
    let mut h1_range: Option<std::ops::Range<usize>> = None;
    let mut text = String::new();
    for (event, range) in Parser::new_ext(body, opts).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading {
                level: HeadingLevel::H1,
                ..
            }) => {
                in_h1 = true;
                h1_range = Some(range);
                text.clear();
            }
            Event::End(TagEnd::Heading(HeadingLevel::H1)) if in_h1 => {
                if !text.trim().is_empty()
                    && let Some(span) = h1_range
                {
                    let abs_start = bom_len + body_offset + span.start;
                    let abs_end = bom_len + body_offset + span.end;
                    let original = &markdown[abs_start..abs_end];
                    let trailing_eol = if original.ends_with("\r\n") {
                        "\r\n"
                    } else if original.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    let mut out = String::with_capacity(
                        markdown.len() - original.len() + clean_title.len() + 4,
                    );
                    out.push_str(&markdown[..abs_start]);
                    out.push_str("# ");
                    out.push_str(clean_title);
                    out.push_str(trailing_eol);
                    out.push_str(&markdown[abs_end..]);
                    return Some(out);
                }
                in_h1 = false;
                h1_range = None;
            }
            Event::Text(t) | Event::Code(t) if in_h1 => {
                text.push_str(&t);
            }
            Event::SoftBreak | Event::HardBreak if in_h1 => {
                text.push(' ');
            }
            _ => {}
        }
    }
    None
}

const WINDOWS_RESERVED_FILENAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Maximum character count for a filename stem derived from a heading.
const MAX_SYNCED_FILENAME_CHARS: usize = 120;

/// Sanitizes a Markdown heading into a safe, cross-platform Windows-compatible filename stem.
/// Returns `None` if the resulting stem would be empty, `.`/`..`, or a Windows reserved device name.
pub fn sanitize_heading_for_filename(heading: &str) -> Option<String> {
    let mut out = String::with_capacity(heading.len().min(MAX_SYNCED_FILENAME_CHARS * 4));
    let mut prev_space = false;
    let mut char_count = 0usize;

    for ch in heading.trim().chars() {
        let forbidden = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (ch as u32) < 0x20;
        let normalized = if forbidden || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if normalized == ' ' {
            if !prev_space && !out.is_empty() {
                if char_count >= MAX_SYNCED_FILENAME_CHARS {
                    break;
                }
                out.push(' ');
                char_count += 1;
                prev_space = true;
            }
        } else {
            if char_count >= MAX_SYNCED_FILENAME_CHARS {
                break;
            }
            out.push(normalized);
            char_count += 1;
            prev_space = false;
        }
    }

    // Windows forbids trailing spaces and trailing dots on path components.
    let trimmed = out.trim_end_matches([' ', '.']).trim_start_matches(' ');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }

    let before_dot = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = before_dot.to_ascii_uppercase();
    if WINDOWS_RESERVED_FILENAMES.contains(&upper.as_str()) {
        return None;
    }

    Some(trimmed.to_string())
}

/// Computes a URL/anchor-friendly heading slug matching both English and Chinese headings.
pub fn slugify_heading(text: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                slug.push(lc);
            }
            last_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Checks if a link destination is an external URI scheme (`http://`, `https://`, `mailto:`, etc.).
pub fn is_external_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("ftp://")
        || lower.starts_with("tel:")
}

/// Parses a `[[target#heading|alias]]` inner specification.
pub fn parse_wikilink_inner(inner: &str) -> (String, Option<String>, Option<String>) {
    let (target_part, alias) = match inner.split_once('|') {
        Some((t, a)) => {
            let a = a.trim();
            (t.trim(), (!a.is_empty()).then(|| a.to_string()))
        }
        None => (inner.trim(), None),
    };

    let (path, heading) = match target_part.split_once('#') {
        Some((p, h)) => {
            let h = h.trim();
            (p.trim(), (!h.is_empty()).then(|| h.to_string()))
        }
        None => (target_part, None),
    };

    (path.to_string(), heading, alias)
}

struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    fn line_of_byte(&self, byte_offset: usize) -> u32 {
        let idx = self
            .line_starts
            .partition_point(|&start| start <= byte_offset);
        idx.max(1) as u32
    }

    fn range(&self, start_in_text: usize, end_in_text: usize, byte_base: usize) -> SourceRange {
        let clamped_end = if end_in_text > start_in_text {
            end_in_text.saturating_sub(1)
        } else {
            start_in_text
        };
        SourceRange {
            start_byte: byte_base + start_in_text,
            end_byte: byte_base + end_in_text,
            start_line: self.line_of_byte(start_in_text),
            end_line: self.line_of_byte(clamped_end),
        }
    }

    fn line_snippet(&self, text: &str, byte_offset: usize) -> String {
        let line_idx = self
            .line_starts
            .partition_point(|&start| start <= byte_offset)
            .saturating_sub(1);
        let line_start = self.line_starts.get(line_idx).copied().unwrap_or(0);
        let line_end = self
            .line_starts
            .get(line_idx + 1)
            .copied()
            .unwrap_or(text.len());
        let raw = text[line_start..line_end]
            .trim_end_matches(['\r', '\n'])
            .trim();
        truncate_chars(raw, 180)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let end_byte = s
        .char_indices()
        .nth(max_chars)
        .map(|(b, _)| b)
        .unwrap_or(s.len());
    format!("{}…", &s[..end_byte])
}

/// Extracts optional leading YAML frontmatter (`--- ... ---`) without mutating source text.
fn extract_frontmatter(
    text: &str,
    byte_base: usize,
    line_index: &LineIndex,
) -> (Option<FrontmatterSummary>, usize) {
    let first_line_end = if text.starts_with("---\r\n") {
        5
    } else if text.starts_with("---\n") {
        4
    } else {
        return (None, 0);
    };

    let mut pos = first_line_end;
    let mut closing_start = None;
    let mut closing_after = None;

    while pos <= text.len() {
        let rest = &text[pos..];
        let line_len = rest.find('\n').map(|i| i + 1).unwrap_or(rest.len());
        let line = rest[..line_len].trim_end_matches(['\r', '\n']);
        if line == "---" || line == "..." {
            closing_start = Some(pos);
            closing_after = Some(pos + line_len);
            break;
        }
        if line_len == 0 {
            break;
        }
        pos += line_len;
    }

    let (Some(yaml_end), Some(body_start)) = (closing_start, closing_after) else {
        return (None, 0);
    };

    let yaml_block = &text[first_line_end..yaml_end];
    let mut title = None;
    let mut tags = Vec::new();
    let mut aliases = Vec::new();
    let mut entries = Vec::new();
    let mut unknown_key_count = 0usize;
    let mut active_list_key: Option<&'static str> = None;

    for raw_line in yaml_block.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Indented list item (`- value`)
        if let Some(item_raw) = trimmed.strip_prefix("- ") {
            let val = unquote_yaml_scalar(item_raw.trim());
            if !val.is_empty() {
                match active_list_key {
                    Some("tags") => {
                        let cleaned = val.trim_start_matches('#').to_string();
                        if !cleaned.is_empty() {
                            tags.push(cleaned);
                        }
                    }
                    Some("aliases") => aliases.push(val),
                    _ => {}
                }
            }
            continue;
        }

        // Top-level key: value (not indented)
        if !raw_line.starts_with([' ', '\t'])
            && let Some((k_raw, v_raw)) = raw_line.split_once(':')
        {
            let key = k_raw.trim();
            let val = v_raw.trim();
            active_list_key = None;

            match key.to_ascii_lowercase().as_str() {
                "title" => {
                    let v = unquote_yaml_scalar(val);
                    if !v.is_empty() {
                        entries.push(("title".to_string(), v.clone()));
                        title = Some(v);
                    }
                }
                "tags" | "tag" => {
                    if val.is_empty() {
                        active_list_key = Some("tags");
                    } else {
                        for item in parse_yaml_inline_list(val) {
                            let cleaned = item.trim_start_matches('#').to_string();
                            if !cleaned.is_empty() {
                                tags.push(cleaned);
                            }
                        }
                    }
                }
                "aliases" | "alias" => {
                    if val.is_empty() {
                        active_list_key = Some("aliases");
                    } else {
                        aliases.extend(parse_yaml_inline_list(val));
                    }
                }
                _ => {
                    unknown_key_count += 1;
                    let display_val = if val.is_empty() {
                        "(嵌套结构，原文保留)".to_string()
                    } else {
                        truncate_chars(&unquote_yaml_scalar(val), 80)
                    };
                    entries.push((key.to_string(), display_val));
                }
            }
        }
    }

    if !tags.is_empty() {
        entries.push(("tags".to_string(), tags.join(", ")));
    }
    if !aliases.is_empty() {
        entries.push(("aliases".to_string(), aliases.join(", ")));
    }

    let summary = FrontmatterSummary {
        title,
        tags,
        aliases,
        entries,
        unknown_key_count,
        range: line_index.range(0, body_start, byte_base),
    };
    (Some(summary), body_start)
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

fn parse_yaml_inline_list(raw: &str) -> Vec<String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    inner
        .split([',', ' '])
        .map(unquote_yaml_scalar)
        .filter(|s| !s.is_empty())
        .collect()
}

fn push_unique_tag(tag: &str, tags: &mut Vec<String>, seen: &mut HashSet<String>) {
    let cleaned = tag.trim().trim_start_matches('#');
    if cleaned.is_empty() {
        return;
    }
    let key = cleaned.to_lowercase();
    if seen.insert(key) {
        tags.push(cleaned.to_string());
    }
}

fn heading_level_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

enum Container {
    Root(Vec<PreviewBlock>),
    Heading {
        level: u8,
        start: usize,
        inlines: Vec<PreviewInline>,
        plain_text: String,
    },
    Paragraph {
        start: usize,
        inlines: Vec<PreviewInline>,
    },
    CodeBlock {
        language: Option<String>,
        start: usize,
        code: String,
    },
    BlockQuote {
        start: usize,
        blocks: Vec<PreviewBlock>,
    },
    List {
        ordered_start: Option<u64>,
        start: usize,
        items: Vec<PreviewListItem>,
    },
    ListItem {
        start: usize,
        task_checked: Option<bool>,
        blocks: Vec<PreviewBlock>,
        inline_buf: Vec<PreviewInline>,
    },
    Table {
        start: usize,
        headers: Vec<Vec<PreviewInline>>,
        rows: Vec<Vec<Vec<PreviewInline>>>,
        in_head: bool,
        current_row: Vec<Vec<PreviewInline>>,
    },
    TableCell {
        inlines: Vec<PreviewInline>,
    },
    HtmlBlock {
        start: usize,
        raw: String,
    },
    Strong(Vec<PreviewInline>),
    Emphasis(Vec<PreviewInline>),
    Strikethrough(Vec<PreviewInline>),
    Link {
        url: String,
        title: String,
        start: usize,
        inlines: Vec<PreviewInline>,
    },
    Image {
        url: String,
        start: usize,
        alt: String,
    },
}

struct PreviewBuilder<'a> {
    full_text: &'a str,
    _body_start_byte: usize,
    byte_base: usize,
    line_index: &'a LineIndex,
    headings: &'a mut Vec<HeadingEntry>,
    heading_stack: &'a mut Vec<(u8, String)>,
    tags: &'a mut Vec<String>,
    seen_tags: &'a mut HashSet<String>,
    links: &'a mut Vec<ExtractedLinkContext>,
    chunks: &'a mut Vec<MarkdownChunk>,
    stack: Vec<Container>,
    pending_text: String,
    pending_text_start: Option<usize>,
    pending_text_end: usize,
}

impl<'a> PreviewBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        full_text: &'a str,
        body_start_byte: usize,
        byte_base: usize,
        line_index: &'a LineIndex,
        headings: &'a mut Vec<HeadingEntry>,
        heading_stack: &'a mut Vec<(u8, String)>,
        tags: &'a mut Vec<String>,
        seen_tags: &'a mut HashSet<String>,
        links: &'a mut Vec<ExtractedLinkContext>,
        chunks: &'a mut Vec<MarkdownChunk>,
    ) -> Self {
        Self {
            full_text,
            _body_start_byte: body_start_byte,
            byte_base,
            line_index,
            headings,
            heading_stack,
            tags,
            seen_tags,
            links,
            chunks,
            stack: vec![Container::Root(Vec::new())],
            pending_text: String::new(),
            pending_text_start: None,
            pending_text_end: 0,
        }
    }

    fn flush_pending_text(&mut self) {
        let Some(text_start) = self.pending_text_start.take() else {
            return;
        };
        let text_end = self.pending_text_end;
        let text = std::mem::take(&mut self.pending_text);
        if text.is_empty() {
            return;
        }
        self.append_heading_plain(&text);
        let inlines = self.scan_extensions_in_text(&text, text_start, text_end);
        for inline in inlines {
            self.push_inline(inline);
        }
    }

    fn current_heading_path(&self) -> Vec<String> {
        self.heading_stack.iter().map(|(_, t)| t.clone()).collect()
    }

    fn is_inside_code_or_html(&self) -> bool {
        matches!(
            self.stack.last(),
            Some(
                Container::CodeBlock { .. } | Container::HtmlBlock { .. } | Container::Image { .. }
            )
        )
    }

    fn is_top_level_block_parent(&self) -> bool {
        self.stack.len() == 1
    }

    fn handle_event(&mut self, event: Event<'_>, start: usize, end: usize) {
        if !matches!(event, Event::Text(_)) {
            self.flush_pending_text();
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    self.stack.push(Container::Heading {
                        level: heading_level_to_u8(level),
                        start,
                        inlines: Vec::new(),
                        plain_text: String::new(),
                    });
                }
                Tag::Paragraph => {
                    self.stack.push(Container::Paragraph {
                        start,
                        inlines: Vec::new(),
                    });
                }
                Tag::CodeBlock(kind) => {
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => {
                            let lang = info.split_whitespace().next().unwrap_or("").trim();
                            (!lang.is_empty()).then(|| lang.to_string())
                        }
                        CodeBlockKind::Indented => None,
                    };
                    self.stack.push(Container::CodeBlock {
                        language,
                        start,
                        code: String::new(),
                    });
                }
                Tag::BlockQuote(_) => {
                    self.stack.push(Container::BlockQuote {
                        start,
                        blocks: Vec::new(),
                    });
                }
                Tag::List(ordered_start) => {
                    self.stack.push(Container::List {
                        ordered_start,
                        start,
                        items: Vec::new(),
                    });
                }
                Tag::Item => {
                    self.stack.push(Container::ListItem {
                        start,
                        task_checked: None,
                        blocks: Vec::new(),
                        inline_buf: Vec::new(),
                    });
                }
                Tag::Table(_) => {
                    self.stack.push(Container::Table {
                        start,
                        headers: Vec::new(),
                        rows: Vec::new(),
                        in_head: false,
                        current_row: Vec::new(),
                    });
                }
                Tag::TableHead => {
                    if let Some(Container::Table {
                        in_head,
                        current_row,
                        ..
                    }) = self.stack.last_mut()
                    {
                        *in_head = true;
                        current_row.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(Container::Table { current_row, .. }) = self.stack.last_mut() {
                        current_row.clear();
                    }
                }
                Tag::TableCell => {
                    self.stack.push(Container::TableCell {
                        inlines: Vec::new(),
                    });
                }
                Tag::HtmlBlock => {
                    self.stack.push(Container::HtmlBlock {
                        start,
                        raw: String::new(),
                    });
                }
                Tag::Strong => self.stack.push(Container::Strong(Vec::new())),
                Tag::Emphasis => self.stack.push(Container::Emphasis(Vec::new())),
                Tag::Strikethrough => self.stack.push(Container::Strikethrough(Vec::new())),
                Tag::Link {
                    dest_url, title, ..
                } => {
                    self.stack.push(Container::Link {
                        url: dest_url.to_string(),
                        title: title.to_string(),
                        start,
                        inlines: Vec::new(),
                    });
                }
                Tag::Image { dest_url, .. } => {
                    self.stack.push(Container::Image {
                        url: dest_url.to_string(),
                        start,
                        alt: String::new(),
                    });
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Heading(_) => {
                    if let Some(Container::Heading {
                        level,
                        start: h_start,
                        inlines,
                        plain_text,
                    }) = self.stack.pop()
                    {
                        let text = plain_text.trim().to_string();
                        let range = self.line_index.range(h_start, end, self.byte_base);
                        while let Some((top_lvl, _)) = self.heading_stack.last() {
                            if *top_lvl >= level {
                                self.heading_stack.pop();
                            } else {
                                break;
                            }
                        }
                        self.heading_stack.push((level, text.clone()));
                        let heading_path = self.current_heading_path();
                        self.headings.push(HeadingEntry {
                            level,
                            text: text.clone(),
                            slug: slugify_heading(&text),
                            heading_path: heading_path.clone(),
                            range,
                        });
                        if !text.is_empty() {
                            self.chunks.push(MarkdownChunk {
                                kind: ChunkKind::Heading,
                                heading_path,
                                range,
                                raw_text: self.slice_source(h_start, end),
                                truncated: false,
                            });
                        }
                        self.push_block(PreviewBlock::Heading {
                            level,
                            text,
                            inlines,
                            range,
                        });
                    }
                }
                TagEnd::Paragraph => {
                    if let Some(Container::Paragraph {
                        start: p_start,
                        inlines,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(p_start, end, self.byte_base);
                        if self.is_top_level_block_parent() {
                            self.push_text_chunks(ChunkKind::Paragraph, p_start, end);
                        }
                        self.push_block(PreviewBlock::Paragraph { inlines, range });
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(Container::CodeBlock {
                        language,
                        start: c_start,
                        code,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(c_start, end, self.byte_base);
                        let unsupported_notice = language.as_deref().and_then(|lang| {
                            let l = lang.to_ascii_lowercase();
                            if l == "mermaid" {
                                Some(
                                    "Mermaid 图表渲染属于 S6 扩展阶段；当前保留源码展示"
                                        .to_string(),
                                )
                            } else if l == "math" || l == "latex" || l == "katex" {
                                Some("数学公式排版属于 S6 扩展阶段；当前保留源码展示".to_string())
                            } else {
                                None
                            }
                        });
                        if self.is_top_level_block_parent() {
                            self.push_code_chunks(c_start, end);
                        }
                        self.push_block(PreviewBlock::CodeBlock {
                            language,
                            code,
                            unsupported_notice,
                            range,
                        });
                    }
                }
                TagEnd::BlockQuote(_) => {
                    if let Some(Container::BlockQuote {
                        start: q_start,
                        blocks,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(q_start, end, self.byte_base);
                        if self.is_top_level_block_parent() {
                            self.push_text_chunks(ChunkKind::BlockQuote, q_start, end);
                        }
                        self.push_block(PreviewBlock::BlockQuote { blocks, range });
                    }
                }
                TagEnd::List(_) => {
                    if let Some(Container::List {
                        ordered_start,
                        start: l_start,
                        items,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(l_start, end, self.byte_base);
                        if self.is_top_level_block_parent() {
                            self.push_text_chunks(ChunkKind::List, l_start, end);
                        }
                        self.push_block(PreviewBlock::List {
                            ordered_start,
                            items,
                            range,
                        });
                    }
                }
                TagEnd::Item => {
                    if let Some(Container::ListItem {
                        start: i_start,
                        task_checked,
                        mut blocks,
                        inline_buf,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(i_start, end, self.byte_base);
                        if !inline_buf.is_empty() {
                            blocks.insert(
                                0,
                                PreviewBlock::Paragraph {
                                    inlines: inline_buf,
                                    range,
                                },
                            );
                        }
                        if let Some(Container::List { items, .. }) = self.stack.last_mut() {
                            items.push(PreviewListItem {
                                task_checked,
                                blocks,
                                range,
                            });
                        }
                    }
                }
                TagEnd::TableHead => {
                    if let Some(Container::Table {
                        in_head,
                        headers,
                        current_row,
                        ..
                    }) = self.stack.last_mut()
                    {
                        *headers = std::mem::take(current_row);
                        *in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(Container::Table {
                        in_head,
                        rows,
                        current_row,
                        ..
                    }) = self.stack.last_mut()
                        && !*in_head
                        && !current_row.is_empty()
                    {
                        rows.push(std::mem::take(current_row));
                    }
                }
                TagEnd::TableCell => {
                    if let Some(Container::TableCell { inlines }) = self.stack.pop()
                        && let Some(Container::Table { current_row, .. }) = self.stack.last_mut()
                    {
                        current_row.push(inlines);
                    }
                }
                TagEnd::Table => {
                    if let Some(Container::Table {
                        start: t_start,
                        headers,
                        rows,
                        ..
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(t_start, end, self.byte_base);
                        if self.is_top_level_block_parent() {
                            self.push_text_chunks(ChunkKind::Table, t_start, end);
                        }
                        self.push_block(PreviewBlock::Table {
                            headers,
                            rows,
                            range,
                        });
                    }
                }
                TagEnd::HtmlBlock => {
                    if let Some(Container::HtmlBlock {
                        start: html_start,
                        raw,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(html_start, end, self.byte_base);
                        if self.is_top_level_block_parent() {
                            self.push_text_chunks(ChunkKind::RawHtml, html_start, end);
                        }
                        self.push_block(PreviewBlock::RawHtml { raw, range });
                    }
                }
                TagEnd::Strong => {
                    if let Some(Container::Strong(children)) = self.stack.pop() {
                        self.push_inline(PreviewInline::Strong(children));
                    }
                }
                TagEnd::Emphasis => {
                    if let Some(Container::Emphasis(children)) = self.stack.pop() {
                        self.push_inline(PreviewInline::Emphasis(children));
                    }
                }
                TagEnd::Strikethrough => {
                    if let Some(Container::Strikethrough(children)) = self.stack.pop() {
                        self.push_inline(PreviewInline::Strikethrough(children));
                    }
                }
                TagEnd::Link => {
                    if let Some(Container::Link {
                        url,
                        title,
                        start: l_start,
                        inlines,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(l_start, end, self.byte_base);
                        let external = is_external_url(&url);
                        let (target_path, target_heading) = split_url_fragment(&url);
                        let alias = collect_inline_plain_text(&inlines);
                        self.links.push(ExtractedLinkContext {
                            link: ExtractedLink {
                                kind: LinkKind::MarkdownLink,
                                raw_target: url.clone(),
                                target_path,
                                target_heading,
                                alias: (!alias.is_empty()).then_some(alias),
                                range,
                            },
                            heading_path: self.current_heading_path(),
                            snippet: self.line_index.line_snippet(self.full_text, l_start),
                        });
                        self.push_inline(PreviewInline::Link {
                            url,
                            title,
                            inlines,
                            is_external: external,
                            range,
                        });
                    }
                }
                TagEnd::Image => {
                    if let Some(Container::Image {
                        url,
                        start: img_start,
                        alt,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(img_start, end, self.byte_base);
                        let remote = is_external_url(&url);
                        let (target_path, _) = split_url_fragment(&url);
                        self.links.push(ExtractedLinkContext {
                            link: ExtractedLink {
                                kind: LinkKind::MarkdownImage,
                                raw_target: url.clone(),
                                target_path,
                                target_heading: None,
                                alias: (!alt.is_empty()).then(|| alt.clone()),
                                range,
                            },
                            heading_path: self.current_heading_path(),
                            snippet: self.line_index.line_snippet(self.full_text, img_start),
                        });
                        self.push_inline(PreviewInline::Image {
                            url,
                            alt,
                            is_remote: remote,
                            range,
                        });
                    }
                }
                _ => {}
            },
            Event::Text(txt) => {
                if let Some(Container::CodeBlock { code, .. }) = self.stack.last_mut() {
                    code.push_str(&txt);
                    return;
                }
                if let Some(Container::Image { alt, .. }) = self.stack.last_mut() {
                    alt.push_str(&txt);
                    return;
                }
                if let Some(Container::HtmlBlock { raw, .. }) = self.stack.last_mut() {
                    raw.push_str(&txt);
                    return;
                }
                if self.pending_text_start.is_none() {
                    self.pending_text_start = Some(start);
                    self.pending_text_end = end;
                    self.pending_text.push_str(&txt);
                } else {
                    self.pending_text_end = end.max(self.pending_text_end);
                    self.pending_text.push_str(&txt);
                }
            }
            Event::Code(code) => {
                if let Some(Container::Image { alt, .. }) = self.stack.last_mut() {
                    alt.push_str(&code);
                    return;
                }
                self.append_heading_plain(&code);
                self.push_inline(PreviewInline::InlineCode(code.to_string()));
            }
            Event::InlineMath(math) => {
                self.append_heading_plain(&math);
                self.push_inline(PreviewInline::UnsupportedInline {
                    label: "行内公式".to_string(),
                    raw: format!("${math}$"),
                });
            }
            Event::DisplayMath(math) => {
                let range = self.line_index.range(start, end, self.byte_base);
                self.push_block(PreviewBlock::UnsupportedBlock {
                    label: "数学公式（S6 阶段支持，保留原文）".to_string(),
                    raw: format!("$$\n{math}\n$$"),
                    range,
                });
            }
            Event::Html(html) => {
                if let Some(Container::HtmlBlock { raw, .. }) = self.stack.last_mut() {
                    raw.push_str(&html);
                } else {
                    let range = self.line_index.range(start, end, self.byte_base);
                    self.push_block(PreviewBlock::RawHtml {
                        raw: html.to_string(),
                        range,
                    });
                }
            }
            Event::InlineHtml(html) => {
                self.push_inline(PreviewInline::RawHtml(html.to_string()));
            }
            Event::SoftBreak => {
                if !self.is_inside_code_or_html() {
                    self.append_heading_plain(" ");
                    self.push_inline(PreviewInline::SoftBreak);
                }
            }
            Event::HardBreak => {
                if !self.is_inside_code_or_html() {
                    self.append_heading_plain(" ");
                    self.push_inline(PreviewInline::HardBreak);
                }
            }
            Event::Rule => {
                let range = self.line_index.range(start, end, self.byte_base);
                self.push_block(PreviewBlock::ThematicBreak { range });
            }
            Event::TaskListMarker(checked) => {
                if let Some(Container::ListItem { task_checked, .. }) = self.stack.last_mut() {
                    *task_checked = Some(checked);
                }
            }
            Event::FootnoteReference(label) => {
                self.push_inline(PreviewInline::InlineCode(format!("[^{label}]")));
            }
        }
    }

    fn append_heading_plain(&mut self, text: &str) {
        for container in self.stack.iter_mut().rev() {
            if let Container::Heading { plain_text, .. } = container {
                plain_text.push_str(text);
                break;
            }
        }
    }

    fn push_inline(&mut self, inline: PreviewInline) {
        match self.stack.last_mut() {
            Some(Container::Heading { inlines, .. })
            | Some(Container::Paragraph { inlines, .. })
            | Some(Container::TableCell { inlines })
            | Some(Container::Strong(inlines))
            | Some(Container::Emphasis(inlines))
            | Some(Container::Strikethrough(inlines))
            | Some(Container::Link { inlines, .. }) => inlines.push(inline),
            Some(Container::ListItem { inline_buf, .. }) => inline_buf.push(inline),
            _ => {}
        }
    }

    fn push_block(&mut self, block: PreviewBlock) {
        match self.stack.last_mut() {
            Some(Container::Root(blocks)) | Some(Container::BlockQuote { blocks, .. }) => {
                blocks.push(block);
            }
            Some(Container::ListItem {
                blocks, inline_buf, ..
            }) => {
                if !inline_buf.is_empty() {
                    let flushed = std::mem::take(inline_buf);
                    blocks.push(PreviewBlock::Paragraph {
                        inlines: flushed,
                        range: SourceRange::default(),
                    });
                }
                blocks.push(block);
            }
            _ => {}
        }
    }

    fn slice_source(&self, start: usize, end: usize) -> String {
        let s = start.min(self.full_text.len());
        let e = end.min(self.full_text.len()).max(s);
        self.full_text[s..e]
            .trim_end_matches(['\r', '\n'])
            .to_string()
    }

    fn push_text_chunks(&mut self, kind: ChunkKind, start: usize, end: usize) {
        let raw = self.slice_source(start, end);
        if raw.trim().is_empty() {
            return;
        }
        let heading_path = self.current_heading_path();
        if raw.len() <= MAX_TEXT_CHUNK_BYTES {
            self.chunks.push(MarkdownChunk {
                kind,
                heading_path,
                range: self.line_index.range(start, end, self.byte_base),
                raw_text: raw,
                truncated: false,
            });
            return;
        }

        // Split oversized blocks cleanly along line boundaries.
        self.split_by_lines(kind, heading_path, start, end, MAX_TEXT_CHUNK_BYTES, false);
    }

    /// Keeps code fences whole up to `MAX_CODE_CHUNK_BYTES`; for oversized code blocks,
    /// splits on explicit line boundaries and marks `truncated = true` (spec section 12.3).
    fn push_code_chunks(&mut self, start: usize, end: usize) {
        let raw = self.slice_source(start, end);
        if raw.trim().is_empty() {
            return;
        }
        let heading_path = self.current_heading_path();
        if raw.len() <= MAX_CODE_CHUNK_BYTES {
            self.chunks.push(MarkdownChunk {
                kind: ChunkKind::CodeBlock,
                heading_path,
                range: self.line_index.range(start, end, self.byte_base),
                raw_text: raw,
                truncated: false,
            });
            return;
        }

        self.split_by_lines(
            ChunkKind::CodeBlock,
            heading_path,
            start,
            end,
            MAX_CODE_CHUNK_BYTES,
            true,
        );
    }

    fn split_by_lines(
        &mut self,
        kind: ChunkKind,
        heading_path: Vec<String>,
        start: usize,
        end: usize,
        budget_bytes: usize,
        mark_truncated: bool,
    ) {
        let s = start.min(self.full_text.len());
        let e = end.min(self.full_text.len()).max(s);
        let slice = &self.full_text[s..e];

        let mut chunk_rel_start = 0usize;
        let mut cursor = 0usize;

        while cursor < slice.len() {
            let line_len = slice[cursor..]
                .find('\n')
                .map(|i| i + 1)
                .unwrap_or(slice.len() - cursor);
            let next_cursor = cursor + line_len;

            if next_cursor - chunk_rel_start > budget_bytes && cursor > chunk_rel_start {
                let text_piece = slice[chunk_rel_start..cursor]
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                if !text_piece.trim().is_empty() {
                    self.chunks.push(MarkdownChunk {
                        kind,
                        heading_path: heading_path.clone(),
                        range: self.line_index.range(
                            s + chunk_rel_start,
                            s + cursor,
                            self.byte_base,
                        ),
                        raw_text: text_piece,
                        truncated: mark_truncated,
                    });
                }
                chunk_rel_start = cursor;
            }
            cursor = next_cursor;
        }

        if chunk_rel_start < slice.len() {
            let text_piece = slice[chunk_rel_start..]
                .trim_end_matches(['\r', '\n'])
                .to_string();
            if !text_piece.trim().is_empty() {
                self.chunks.push(MarkdownChunk {
                    kind,
                    heading_path,
                    range: self
                        .line_index
                        .range(s + chunk_rel_start, e, self.byte_base),
                    raw_text: text_piece,
                    truncated: mark_truncated,
                });
            }
        }
    }

    /// Scans coalesced plain text events for `![[embed]]`, `[[wikilink]]`, and `#tag` extensions,
    /// recording extracted links and tags with exact source byte ranges.
    fn scan_extensions_in_text(
        &mut self,
        text: &str,
        text_start: usize,
        text_end: usize,
    ) -> Vec<PreviewInline> {
        let mut out = Vec::new();
        let bytes = text.as_bytes();
        let mut plain_start = 0usize;
        let mut i = 0usize;
        let raw_span = &self.full_text
            [text_start.min(self.full_text.len())..text_end.min(self.full_text.len())];
        let direct_byte_map = raw_span.len() == text.len();

        let inside_link = self
            .stack
            .iter()
            .any(|c| matches!(c, Container::Link { .. }));

        while i < bytes.len() {
            // 1. `![[embed]]`
            if !inside_link
                && text[i..].starts_with("![[")
                && let Some(close_rel) = text[i + 3..].find("]]")
            {
                let inner = &text[i + 3..i + 3 + close_rel];
                if !inner.is_empty() && !inner.contains('\n') {
                    if plain_start < i {
                        out.push(PreviewInline::Text(text[plain_start..i].to_string()));
                    }
                    let token_end = i + 3 + close_rel + 2;
                    let (target_path, _, alt) = parse_wikilink_inner(inner);
                    let (abs_s, abs_e) = if direct_byte_map {
                        (text_start + i, text_start + token_end)
                    } else if let Some(found) = raw_span.find(&text[i..token_end]) {
                        (text_start + found, text_start + found + (token_end - i))
                    } else {
                        (text_start, text_end)
                    };
                    let range = self.line_index.range(abs_s, abs_e, self.byte_base);
                    self.links.push(ExtractedLinkContext {
                        link: ExtractedLink {
                            kind: LinkKind::WikiEmbed,
                            raw_target: inner.to_string(),
                            target_path: target_path.clone(),
                            target_heading: None,
                            alias: alt.clone(),
                            range,
                        },
                        heading_path: self.current_heading_path(),
                        snippet: self.line_index.line_snippet(self.full_text, abs_s),
                    });
                    out.push(PreviewInline::WikiEmbed {
                        raw_target: inner.to_string(),
                        target_path,
                        alt,
                        range,
                    });
                    i = token_end;
                    plain_start = i;
                    continue;
                }
            }

            // 2. `[[wikilink]]`
            if !inside_link
                && text[i..].starts_with("[[")
                && let Some(close_rel) = text[i + 2..].find("]]")
            {
                let inner = &text[i + 2..i + 2 + close_rel];
                if !inner.is_empty() && !inner.contains('\n') {
                    if plain_start < i {
                        out.push(PreviewInline::Text(text[plain_start..i].to_string()));
                    }
                    let token_end = i + 2 + close_rel + 2;
                    let (target_path, target_heading, alias) = parse_wikilink_inner(inner);
                    let display = alias.clone().unwrap_or_else(|| {
                        if let Some(h) = &target_heading {
                            if target_path.is_empty() {
                                format!("#{h}")
                            } else {
                                format!("{target_path} > {h}")
                            }
                        } else {
                            target_path.clone()
                        }
                    });
                    let (abs_s, abs_e) = if direct_byte_map {
                        (text_start + i, text_start + token_end)
                    } else if let Some(found) = raw_span.find(&text[i..token_end]) {
                        (text_start + found, text_start + found + (token_end - i))
                    } else {
                        (text_start, text_end)
                    };
                    let range = self.line_index.range(abs_s, abs_e, self.byte_base);
                    self.links.push(ExtractedLinkContext {
                        link: ExtractedLink {
                            kind: LinkKind::WikiLink,
                            raw_target: inner.to_string(),
                            target_path: target_path.clone(),
                            target_heading: target_heading.clone(),
                            alias,
                            range,
                        },
                        heading_path: self.current_heading_path(),
                        snippet: self.line_index.line_snippet(self.full_text, abs_s),
                    });
                    out.push(PreviewInline::WikiLink {
                        raw_target: inner.to_string(),
                        target_path,
                        target_heading,
                        display,
                        range,
                    });
                    i = token_end;
                    plain_start = i;
                    continue;
                }
            }

            // 3. Inline `#tag`
            if bytes[i] == b'#' && !inside_link {
                let prev_char = text[..i].chars().next_back();
                let valid_boundary = prev_char.is_none_or(|c| {
                    c.is_whitespace() || matches!(c, '（' | '(' | '，' | ',' | '、' | '；' | ';')
                });
                if valid_boundary && let Some((tag_str, tag_end)) = parse_inline_tag(text, i) {
                    if plain_start < i {
                        out.push(PreviewInline::Text(text[plain_start..i].to_string()));
                    }
                    push_unique_tag(&tag_str, self.tags, self.seen_tags);
                    out.push(PreviewInline::Tag(tag_str));
                    i = tag_end;
                    plain_start = i;
                    continue;
                }
            }

            let step = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            i += step;
        }

        if plain_start < text.len() {
            out.push(PreviewInline::Text(text[plain_start..].to_string()));
        }

        out
    }

    fn finish(mut self) -> Vec<PreviewBlock> {
        self.flush_pending_text();
        match self.stack.drain(..).next() {
            Some(Container::Root(blocks)) => blocks,
            _ => Vec::new(),
        }
    }
}

fn split_url_fragment(url: &str) -> (String, Option<String>) {
    if is_external_url(url) {
        return (url.to_string(), None);
    }
    match url.split_once('#') {
        Some((p, h)) => {
            let h = h.trim();
            (p.trim().to_string(), (!h.is_empty()).then(|| h.to_string()))
        }
        None => (url.trim().to_string(), None),
    }
}

fn collect_inline_plain_text(inlines: &[PreviewInline]) -> String {
    let mut out = String::new();
    for item in inlines {
        match item {
            PreviewInline::Text(t) | PreviewInline::InlineCode(t) | PreviewInline::Tag(t) => {
                out.push_str(t)
            }
            PreviewInline::Strong(c)
            | PreviewInline::Emphasis(c)
            | PreviewInline::Strikethrough(c)
            | PreviewInline::Link { inlines: c, .. } => out.push_str(&collect_inline_plain_text(c)),
            PreviewInline::WikiLink { display, .. } => out.push_str(display),
            PreviewInline::Image { alt, .. } => out.push_str(alt),
            PreviewInline::SoftBreak | PreviewInline::HardBreak => out.push(' '),
            _ => {}
        }
    }
    out
}

fn parse_inline_tag(text: &str, hash_idx: usize) -> Option<(String, usize)> {
    let after = &text[hash_idx + 1..];
    let mut end_rel = 0usize;
    let mut has_non_digit = false;

    for (idx, ch) in after.char_indices() {
        let allowed = ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/');
        if !allowed {
            break;
        }
        if !ch.is_ascii_digit() {
            has_non_digit = true;
        }
        end_rel = idx + ch.len_utf8();
    }

    if end_rel == 0 || !has_non_digit {
        return None;
    }

    let raw_tag = &after[..end_rel];
    // Reject hex colors like `#ffffff` / `#1f2937` (exactly 3/6/8 ASCII hex chars).
    if matches!(raw_tag.len(), 3 | 6 | 8) && raw_tag.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    let trimmed = raw_tag.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some((trimmed.to_string(), hash_idx + 1 + trimmed.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_headings_tags_links_with_exact_byte_offsets_after_bom() {
        let doc = "\u{FEFF}---\r\ntitle: 架构设计\r\ntags: [rust, 索引]\r\ncustom_unknown: keep-me\r\n---\r\n\r\n# 架构设计\r\n\r\n正文引用 [[samples/unicode-and-code#代码片段|样本]] 和 ![[diagram.png]] 以及 #开发/S2。\r\n\r\n```rust\r\n// 代码块里的 [[not-a-link]] 与 #not-a-tag 不能被误解析\r\nfn demo() {}\r\n```\r\n";
        let parsed = parse_markdown_bytes(doc.as_bytes()).unwrap();

        assert_eq!(parsed.inferred_title.as_deref(), Some("架构设计"));
        let fm = parsed.frontmatter.as_ref().unwrap();
        assert_eq!(fm.unknown_key_count, 1);
        assert_eq!(fm.range.start_byte, 3); // Immediately after 3-byte UTF-8 BOM.

        assert_eq!(parsed.headings.len(), 1);
        assert_eq!(parsed.headings[0].text, "架构设计");
        assert_eq!(parsed.headings[0].range.start_line, 7);

        assert_eq!(parsed.tags, vec!["rust", "索引", "开发/S2"]);
        assert_eq!(parsed.links.len(), 2);
        assert_eq!(parsed.links[0].link.kind, LinkKind::WikiLink);
        assert_eq!(parsed.links[0].link.target_path, "samples/unicode-and-code");
        assert_eq!(
            parsed.links[0].link.target_heading.as_deref(),
            Some("代码片段")
        );
        assert_eq!(parsed.links[0].link.alias.as_deref(), Some("样本"));

        // Verify exact byte range points back into original raw bytes!
        let slice =
            &doc[parsed.links[0].link.range.start_byte..parsed.links[0].link.range.end_byte];
        assert_eq!(slice, "[[samples/unicode-and-code#代码片段|样本]]");

        assert_eq!(parsed.links[1].link.kind, LinkKind::WikiEmbed);
        assert_eq!(parsed.links[1].link.target_path, "diagram.png");
    }

    #[test]
    fn oversized_code_block_splits_on_line_boundaries_and_marks_truncated() {
        let mut doc = String::from("# Big Code\n\n```rust\n");
        for i in 0..250 {
            doc.push_str(&format!(
                "let line_{i:03} = \"weftleaf_code_example_payload_0123456789\";\n"
            ));
        }
        doc.push_str("```\n");

        let parsed = parse_markdown(&doc);
        let code_chunks: Vec<_> = parsed
            .chunks
            .iter()
            .filter(|c| c.kind == ChunkKind::CodeBlock)
            .collect();
        assert!(code_chunks.len() >= 2);
        assert!(code_chunks.iter().all(|c| c.truncated));
        for c in &code_chunks {
            assert!(c.range.start_line <= c.range.end_line);
            assert!(doc.is_char_boundary(c.range.start_byte));
            assert!(doc.is_char_boundary(c.range.end_byte));
        }
    }

    #[test]
    fn preserves_raw_html_and_remote_image_flags_safely() {
        let doc = "<script>alert(1)</script>\n\n![remote](https://example.com/a.png)\n";
        let parsed = parse_markdown(doc);
        assert!(matches!(
            parsed.preview.blocks.first(),
            Some(PreviewBlock::RawHtml { raw, .. }) if raw.contains("<script>")
        ));
        let has_remote_img = parsed.preview.blocks.iter().any(|b| match b {
            PreviewBlock::Paragraph { inlines, .. } => inlines.iter().any(|i| {
                matches!(
                    i,
                    PreviewInline::Image {
                        is_remote: true,
                        ..
                    }
                )
            }),
            _ => false,
        });
        assert!(has_remote_img);
    }

    #[test]
    fn extracts_primary_h1_heading_and_sanitizes_for_filename() {
        assert_eq!(
            extract_primary_heading("# 自信息量\n\n正文内容").as_deref(),
            Some("自信息量")
        );
        assert_eq!(
            extract_primary_heading("---\ntitle: FM Title\n---\n\n# **粗体** `代码` 标题\n")
                .as_deref(),
            Some("粗体 代码 标题")
        );
        // Code blocks and H2 headings must not be treated as primary H1.
        assert_eq!(
            extract_primary_heading("```bash\n# not a heading\n```\n\n## 二级标题\n"),
            None
        );
        assert_eq!(extract_primary_heading("#   \n\n正文"), None);

        assert_eq!(
            sanitize_heading_for_filename("  信息熵: A/B? *测试*...  ").as_deref(),
            Some("信息熵 A B 测试")
        );
        assert_eq!(sanitize_heading_for_filename("CON"), None);
        assert_eq!(sanitize_heading_for_filename("..."), None);
        assert_eq!(sanitize_heading_for_filename("???"), None);
    }

    #[test]
    fn replaces_primary_h1_preserving_bom_frontmatter_crlf_and_body() {
        assert_eq!(
            replace_primary_heading("# 旧标题\n\n正文第一段\n## 二级标题\n", "新标题").as_deref(),
            Some("# 新标题\n\n正文第一段\n## 二级标题\n")
        );
        // Preserves BOM, frontmatter, and CRLF line endings.
        assert_eq!(
            replace_primary_heading(
                "\u{FEFF}---\r\ntags:\r\n  - 信息论\r\n---\r\n\r\n# 旧标题 ###\r\n\r\n正文",
                "信息论-链式法则"
            )
            .as_deref(),
            Some("\u{FEFF}---\r\ntags:\r\n  - 信息论\r\n---\r\n\r\n# 信息论-链式法则\r\n\r\n正文")
        );
        // Setext H1 heading is replaced cleanly without touching following paragraphs.
        assert_eq!(
            replace_primary_heading("旧 Setext 标题\n=====\n\n正文\n", "新标题").as_deref(),
            Some("# 新标题\n\n正文\n")
        );
        // Ignores `#` inside fenced or indented code blocks and H2 headings.
        assert_eq!(
            replace_primary_heading(
                "```bash\n# comment\n```\n\n    # indented code\n\n## H2\n",
                "新标题"
            ),
            None
        );
        // Blank title returns None.
        assert_eq!(replace_primary_heading("# 旧标题\n", "   "), None);
    }

    #[test]
    fn parses_cjk_strong_emphasis_and_preserves_exact_link_byte_ranges() {
        let doc = "# 用**预畸变（Tustin）**构\n\n用**预畸变双线性变换（Tustin 梯形离散）**构，参见**（核心）[[目标笔记]]**说明。\n";
        let parsed = parse_markdown(doc);

        assert_eq!(parsed.headings.len(), 1);
        assert_eq!(parsed.headings[0].text, "用预畸变（Tustin）构");
        assert_eq!(
            extract_primary_heading(doc).as_deref(),
            Some("用预畸变（Tustin）构")
        );

        match &parsed.preview.blocks[1] {
            PreviewBlock::Paragraph { inlines, .. } => {
                assert!(inlines.iter().any(|inline| matches!(
                    inline,
                    PreviewInline::Strong(children)
                        if children == &[PreviewInline::Text(
                            "预畸变双线性变换（Tustin 梯形离散）".into()
                        )]
                )));
            }
            other => panic!("expected Paragraph, got {other:?}"),
        }

        assert_eq!(parsed.links.len(), 1);
        let range = parsed.links[0].link.range;
        assert_eq!(&doc[range.start_byte..range.end_byte], "[[目标笔记]]");
    }
}
