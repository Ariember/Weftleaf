//! Pure domain types and zero-dependency inspection helpers for read-only image and common file previews.
//!
//! All helpers operate on bounded slices with strict bounds checks and never panic on malformed input.

use serde::{Deserialize, Serialize};

use crate::index::LocalImageFormat;
use crate::model::{SourceRevision, VaultId};

/// Maximum image file size served over IPC for native preview (10 MiB; base64 ~13.33 MiB < 16 MiB frame cap).
pub const MAX_PREVIEW_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// Maximum single image edge (pixels) allowed for in-process decoding (decompression bomb guard).
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;
/// Maximum total pixel count allowed for in-process decoding (~64 MP).
pub const MAX_IMAGE_PIXELS: u64 = 64_000_000;
/// Maximum file size read completely for text preview (1 MiB). Larger text files are head-sliced.
pub const MAX_PREVIEW_TEXT_BYTES: u64 = 1024 * 1024;
/// Prefix read budget when previewing text files larger than `MAX_PREVIEW_TEXT_BYTES` (256 KiB).
pub const MAX_PREVIEW_TEXT_SLICE_BYTES: usize = 256 * 1024;
/// Maximum file size hashed with BLAKE3 when opening a preview (16 MiB) so large media files open instantly.
pub const MAX_PREVIEW_HASH_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum lines returned in a text preview payload so UI rendering stays bounded.
pub const MAX_PREVIEW_TEXT_LINES: usize = 800;
/// Maximum data rows parsed for CSV/TSV table previews (excluding header row).
pub const MAX_TABLE_PREVIEW_ROWS: usize = 200;
/// Maximum columns retained in a CSV/TSV table preview.
pub const MAX_TABLE_PREVIEW_COLS: usize = 64;
/// Maximum archive entries returned for ZIP directory previews.
pub const MAX_ARCHIVE_PREVIEW_ENTRIES: usize = 200;

/// Compact RFC-4648 standard base64 serde adapter for binary payloads in JSON IPC frames.
/// Shrinks binary IPC traffic from ~3.6x (JSON integer arrays) down to 1.33x.
pub mod serde_base64 {
    use serde::{Deserializer, Serializer, de};

    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        let (chunks, rem) = bytes.as_chunks::<3>();
        for chunk in chunks {
            let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push(TABLE[(n & 0x3F) as usize] as char);
        }
        match rem.len() {
            1 => {
                let n = (rem[0] as u32) << 16;
                out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
                out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
                out.push('=');
                out.push('=');
            }
            2 => {
                let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
                out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
                out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
                out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
                out.push('=');
            }
            _ => {}
        }
        out
    }

    pub fn decode(input: &str) -> Result<Vec<u8>, String> {
        let raw = input.as_bytes();
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        if !raw.len().is_multiple_of(4) {
            return Err(format!("invalid base64 length {}", raw.len()));
        }
        let mut out = Vec::with_capacity((raw.len() / 4) * 3);
        for (idx, chunk) in raw.as_chunks::<4>().0.iter().enumerate() {
            let is_last = (idx + 1) * 4 == raw.len();
            let a = decode_val(chunk[0])?;
            let b = decode_val(chunk[1])?;
            let c_pad = chunk[2] == b'=';
            let d_pad = chunk[3] == b'=';

            if (c_pad || d_pad) && !is_last {
                return Err("unexpected base64 padding before final quantum".to_string());
            }
            if c_pad && !d_pad {
                return Err("invalid base64 padding sequence".to_string());
            }

            if c_pad && d_pad {
                out.push((a << 2) | (b >> 4));
            } else if d_pad {
                let c = decode_val(chunk[2])?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
            } else {
                let c = decode_val(chunk[2])?;
                let d = decode_val(chunk[3])?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
                out.push((c << 6) | d);
            }
        }
        Ok(out)
    }

    fn decode_val(byte: u8) -> Result<u8, String> {
        match byte {
            b'A'..=b'Z' => Ok(byte - b'A'),
            b'a'..=b'z' => Ok(byte - b'a' + 26),
            b'0'..=b'9' => Ok(byte - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            other => Err(format!("invalid base64 byte 0x{other:02X}")),
        }
    }

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Base64Visitor;

        impl<'de> de::Visitor<'de> for Base64Visitor {
            type Value = Vec<u8>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a base64 string or byte sequence")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                decode(v).map_err(E::custom)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: de::SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element::<u8>()? {
                    out.push(byte);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(Base64Visitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilePreviewCategory {
    Image,
    Svg,
    Table,
    Json,
    Toml,
    Yaml,
    Markup,
    Code,
    PlainText,
    Pdf,
    Office,
    Archive,
    Audio,
    Video,
    Database,
    Executable,
    Binary,
}

impl FilePreviewCategory {
    pub fn from_path(path: &str) -> Self {
        let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let lower_name = filename.to_ascii_lowercase();
        let ext = extension_lower(filename);

        match ext.as_deref() {
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff") => {
                Self::Image
            }
            Some("svg") => Self::Svg,
            Some("csv" | "tsv") => Self::Table,
            Some("json" | "jsonc" | "jsonl" | "geojson") => Self::Json,
            Some("toml") => Self::Toml,
            Some("yaml" | "yml") => Self::Yaml,
            Some("html" | "htm" | "xhtml" | "xml" | "xsd" | "xsl" | "css" | "scss" | "less") => {
                Self::Markup
            }
            Some(
                "rs" | "py" | "pyi" | "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts"
                | "go" | "java" | "kt" | "kts" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh"
                | "cs" | "sql" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "psd1" | "bat"
                | "cmd" | "lua" | "rb" | "php" | "swift" | "zig" | "vue" | "svelte" | "astro"
                | "graphql" | "gql" | "proto" | "cmake" | "diff" | "patch" | "r" | "dart" | "ex"
                | "exs" | "erl" | "hs" | "scala" | "groovy" | "gradle" | "tf" | "hcl" | "nix" | "v"
                | "sv" | "asm" | "s" | "mmd" | "mermaid",
            ) => Self::Code,
            Some(
                "txt" | "log" | "ini" | "cfg" | "conf" | "env" | "properties" | "lock" | "tex"
                | "bib" | "rst" | "org" | "adoc" | "asciidoc" | "srt" | "vtt" | "ass" | "nfo"
                | "editorconfig" | "gitignore" | "gitattributes" | "gitmodules" | "dockerignore"
                | "npmrc" | "yarnrc" | "nvmrc" | "browserslistrc" | "md" | "markdown",
            ) => Self::PlainText,
            Some("pdf") => Self::Pdf,
            Some(
                "doc" | "docx" | "xls" | "xlsx" | "xlsm" | "ppt" | "pptx" | "odt" | "ods" | "odp"
                | "rtf" | "pages" | "numbers" | "key",
            ) => Self::Office,
            Some("zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab") => {
                Self::Archive
            }
            Some(
                "mp3" | "wav" | "flac" | "ogg" | "oga" | "m4a" | "aac" | "opus" | "wma" | "mid",
            ) => Self::Audio,
            Some(
                "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "flv" | "m4v" | "ts2" | "mpg",
            ) => Self::Video,
            Some("sqlite" | "sqlite3" | "db" | "db-wal" | "db-shm") => Self::Database,
            Some(
                "exe" | "dll" | "msi" | "sys" | "com" | "scr" | "pif" | "lnk" | "vbs" | "vbe"
                | "hta" | "reg" | "cpl" | "msc" | "jar" | "so" | "dylib" | "wasm" | "pdb" | "lib"
                | "obj" | "o",
            ) => Self::Executable,
            _ => match lower_name.as_str() {
                "makefile" | "dockerfile" | "justfile" | "vagrantfile" | "rakefile" | "gemfile"
                | "procfile" | "cmakelists.txt" => Self::Code,
                "readme" | "license" | "copying" | "notice" | "authors" | "changelog"
                | "contributing" | ".gitignore" | ".gitattributes" | ".editorconfig" | ".env"
                | ".env.local" | ".env.example" | ".npmrc" | ".prettierrc" | ".eslintrc" => {
                    Self::PlainText
                }
                _ => Self::Binary,
            },
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "图片",
            Self::Svg => "SVG 矢量图",
            Self::Table => "表格数据",
            Self::Json => "JSON 数据",
            Self::Toml => "TOML 配置",
            Self::Yaml => "YAML 配置",
            Self::Markup => "标记 / 样式",
            Self::Code => "代码文件",
            Self::PlainText => "纯文本",
            Self::Pdf => "PDF 文档",
            Self::Office => "办公文档",
            Self::Archive => "压缩归档",
            Self::Audio => "音频文件",
            Self::Video => "视频文件",
            Self::Database => "数据库文件",
            Self::Executable => "程序 / 库文件",
            Self::Binary => "二进制文件",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveEntrySummary {
    pub path: String,
    pub uncompressed_bytes: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePreviewData {
    pub delimiter: char,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub total_rows: usize,
    pub column_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FilePreviewContent {
    Image {
        format: LocalImageFormat,
        #[serde(with = "serde_base64")]
        bytes: Vec<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dimensions: Option<ImageDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        svg_source: Option<String>,
        #[serde(default)]
        svg_truncated: bool,
    },
    Text {
        language_label: String,
        text: String,
        encoding_label: String,
        line_count: usize,
        total_lines: usize,
        truncated: bool,
        can_open_in_editor: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        formatted_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parse_warning: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        table: Option<TablePreviewData>,
    },
    Archive {
        format_label: String,
        entries: Vec<ArchiveEntrySummary>,
        total_entries: usize,
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Unsupported {
        format_label: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dimensions: Option<ImageDimensions>,
    },
}

/// Authorized read-only preview payload returned by `weftleafd` for images and common non-Markdown files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedFilePreview {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub canonical_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<SourceRevision>,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_ms: Option<i64>,
    pub category: FilePreviewCategory,
    pub mime_hint: String,
    pub allow_system_open: bool,
    pub content: FilePreviewContent,
}

pub fn extension_lower(path: &str) -> Option<String> {
    let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (stem, ext) = filename.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

pub fn is_markdown_path(path: &str) -> bool {
    matches!(extension_lower(path).as_deref(), Some("md" | "markdown"))
}

pub fn is_image_path(path: &str) -> bool {
    matches!(
        extension_lower(path).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff")
    )
}

/// Refuses direct `ShellExecute("open")` on executable/script extensions so preview actions
/// never accidentally run untrusted binaries or scripts inside a vault.
pub fn can_open_with_system(path: &str) -> bool {
    !matches!(
        extension_lower(path).as_deref(),
        Some(
            "exe"
                | "dll"
                | "msi"
                | "msp"
                | "bat"
                | "cmd"
                | "ps1"
                | "psm1"
                | "psd1"
                | "vbs"
                | "vbe"
                | "js"
                | "jse"
                | "wsf"
                | "wsh"
                | "hta"
                | "scr"
                | "com"
                | "pif"
                | "lnk"
                | "reg"
                | "cpl"
                | "msc"
                | "jar"
                | "inf"
                | "sh"
                | "bash"
                | "zsh"
                | "sys"
        )
    )
}

pub fn language_label_for_path(path: &str) -> String {
    let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match extension_lower(filename).as_deref() {
        Some("rs") => "Rust".into(),
        Some("py" | "pyi") => "Python".into(),
        Some("ts" | "mts" | "cts") => "TypeScript".into(),
        Some("tsx") => "TSX".into(),
        Some("js" | "mjs" | "cjs") => "JavaScript".into(),
        Some("jsx") => "JSX".into(),
        Some("json" | "jsonc" | "jsonl" | "geojson") => "JSON".into(),
        Some("toml") => "TOML".into(),
        Some("yaml" | "yml") => "YAML".into(),
        Some("csv") => "CSV".into(),
        Some("tsv") => "TSV".into(),
        Some("html" | "htm" | "xhtml") => "HTML".into(),
        Some("xml" | "xsd" | "xsl") => "XML".into(),
        Some("svg") => "SVG".into(),
        Some("css") => "CSS".into(),
        Some("scss") => "SCSS".into(),
        Some("less") => "Less".into(),
        Some("go") => "Go".into(),
        Some("java") => "Java".into(),
        Some("kt" | "kts") => "Kotlin".into(),
        Some("c") => "C".into(),
        Some("h") => "C/C++ Header".into(),
        Some("cpp" | "cc" | "cxx" | "hpp" | "hh") => "C++".into(),
        Some("cs") => "C#".into(),
        Some("sql") => "SQL".into(),
        Some("sh" | "bash" | "zsh") => "Shell".into(),
        Some("ps1" | "psm1" | "psd1") => "PowerShell".into(),
        Some("bat" | "cmd") => "Batch".into(),
        Some("lua") => "Lua".into(),
        Some("rb") => "Ruby".into(),
        Some("php") => "PHP".into(),
        Some("swift") => "Swift".into(),
        Some("zig") => "Zig".into(),
        Some("vue") => "Vue".into(),
        Some("svelte") => "Svelte".into(),
        Some("diff" | "patch") => "Diff".into(),
        Some("ini" | "cfg" | "conf") => "INI / 配置".into(),
        Some("env") => "ENV".into(),
        Some("log") => "日志".into(),
        Some("txt") => "纯文本".into(),
        Some("lock") => "Lockfile".into(),
        Some("tex" | "bib") => "LaTeX".into(),
        Some("mmd" | "mermaid") => "Mermaid".into(),
        Some(ext) => ext.to_ascii_uppercase(),
        None => {
            if filename.eq_ignore_ascii_case("makefile") {
                "Makefile".into()
            } else if filename.eq_ignore_ascii_case("dockerfile") {
                "Dockerfile".into()
            } else {
                "纯文本".into()
            }
        }
    }
}

pub fn mime_hint_for_path(path: &str) -> String {
    match extension_lower(path).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("tif" | "tiff") => "image/tiff",
        Some("csv") => "text/csv",
        Some("tsv") => "text/tab-separated-values",
        Some("json" | "jsonc" | "jsonl" | "geojson") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("xml" | "xsd" | "xsl") => "application/xml",
        Some("html" | "htm" | "xhtml") => "text/html",
        Some("css") => "text/css",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("7z") => "application/x-7z-compressed",
        Some("rar") => "application/vnd.rar",
        Some("gz" | "tgz") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("flac") => "audio/flac",
        Some("ogg" | "oga") => "audio/ogg",
        Some("m4a") => "audio/mp4",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("avi") => "video/x-msvideo",
        Some("sqlite" | "sqlite3" | "db") => "application/vnd.sqlite3",
        Some("txt" | "log" | "ini" | "cfg" | "conf") => "text/plain",
        _ => match FilePreviewCategory::from_path(path) {
            FilePreviewCategory::Code
            | FilePreviewCategory::PlainText
            | FilePreviewCategory::Markup => "text/plain",
            _ => "application/octet-stream",
        },
    }
    .to_string()
}

pub fn format_file_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KB", bytes as f64 / KIB)
    } else if (bytes as f64) < GIB {
        format!("{:.2} MB", bytes as f64 / MIB)
    } else {
        format!("{:.2} GB", bytes as f64 / GIB)
    }
}

/// Detects supported GPUI image format strictly from file content magic bytes (never trusting
/// filename extensions for raster formats). SVG is accepted only when `allow_svg` is `true` and
/// the UTF-8 header contains an `<svg` element.
pub fn detect_image_format_strict(bytes: &[u8], allow_svg: bool) -> Option<LocalImageFormat> {
    if bytes.len() >= 8 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(LocalImageFormat::Png);
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(LocalImageFormat::Jpeg);
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some(LocalImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(LocalImageFormat::Webp);
    }
    if bytes.len() >= 2 && bytes.starts_with(b"BM") {
        return Some(LocalImageFormat::Bmp);
    }
    if bytes.len() >= 4 && bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some(LocalImageFormat::Ico);
    }
    if bytes.len() >= 4
        && (bytes.starts_with(&[b'I', b'I', 0x2A, 0x00])
            || bytes.starts_with(&[b'M', b'M', 0x00, 0x2A]))
    {
        return Some(LocalImageFormat::Tiff);
    }
    if allow_svg {
        let head = &bytes[..bytes.len().min(4096)];
        if let Ok(text) = std::str::from_utf8(head)
            && text.to_ascii_lowercase().contains("<svg")
        {
            return Some(LocalImageFormat::Svg);
        }
    }
    None
}

/// Detects supported GPUI image format using magic bytes first (handles renamed files cleanly),
/// falling back to file extension.
pub fn detect_image_format_from_bytes_and_path(
    bytes: &[u8],
    path: &str,
) -> Option<LocalImageFormat> {
    if let Some(fmt) = detect_image_format_strict(bytes, false) {
        return Some(fmt);
    }

    match extension_lower(path).as_deref() {
        Some("svg") => detect_image_format_strict(bytes, true),
        Some("png") => Some(LocalImageFormat::Png),
        Some("jpg" | "jpeg") => Some(LocalImageFormat::Jpeg),
        Some("gif") => Some(LocalImageFormat::Gif),
        Some("webp") => Some(LocalImageFormat::Webp),
        Some("bmp") => Some(LocalImageFormat::Bmp),
        Some("ico") => Some(LocalImageFormat::Ico),
        Some("tif" | "tiff") => Some(LocalImageFormat::Tiff),
        _ => None,
    }
}

/// Extracts pixel dimensions directly from image headers without performing a full pixel decode.
pub fn inspect_image_dimensions(format: LocalImageFormat, bytes: &[u8]) -> Option<ImageDimensions> {
    match format {
        LocalImageFormat::Png => inspect_png_dimensions(bytes),
        LocalImageFormat::Jpeg => inspect_jpeg_dimensions(bytes),
        LocalImageFormat::Gif => inspect_gif_dimensions(bytes),
        LocalImageFormat::Webp => inspect_webp_dimensions(bytes),
        LocalImageFormat::Bmp => inspect_bmp_dimensions(bytes),
        LocalImageFormat::Ico => inspect_ico_dimensions(bytes),
        LocalImageFormat::Tiff => inspect_tiff_dimensions(bytes),
        LocalImageFormat::Svg => inspect_svg_dimensions(bytes),
    }
}

/// Guard against decompression bombs before handing image bytes to the renderer (spec section 10.3).
pub fn validate_image_dimensions(dims: Option<ImageDimensions>) -> Result<(), String> {
    let Some(d) = dims else {
        return Ok(());
    };
    if d.width == 0 || d.height == 0 {
        return Err("图片头部的分辨率信息无效（宽或高为 0）".to_string());
    }
    let pixels = (d.width as u64).saturating_mul(d.height as u64);
    if d.width > MAX_IMAGE_DIMENSION || d.height > MAX_IMAGE_DIMENSION || pixels > MAX_IMAGE_PIXELS
    {
        return Err(format!(
            "图片分辨率 {} × {} 超过安全解码上限（最大边 {} px / 总像素 {} MP），已跳过内置渲染",
            d.width,
            d.height,
            MAX_IMAGE_DIMENSION,
            MAX_IMAGE_PIXELS / 1_000_000
        ));
    }
    Ok(())
}

fn inspect_png_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some(ImageDimensions { width, height })
}

fn inspect_gif_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 10 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    Some(ImageDimensions { width, height })
}

fn inspect_bmp_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 26 || &bytes[0..2] != b"BM" {
        return None;
    }
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    if dib_size == 12 {
        let width = u16::from_le_bytes([bytes[18], bytes[19]]) as u32;
        let height = u16::from_le_bytes([bytes[20], bytes[21]]) as u32;
        Some(ImageDimensions { width, height })
    } else {
        let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let height =
            i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        Some(ImageDimensions { width, height })
    }
}

fn inspect_webp_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 30 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" => {
            let w = 1 + (bytes[24] as u32 | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16));
            let h = 1 + (bytes[27] as u32 | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16));
            Some(ImageDimensions {
                width: w,
                height: h,
            })
        }
        b"VP8L" if bytes[20] == 0x2F => {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some(ImageDimensions {
                width: w,
                height: h,
            })
        }
        b"VP8 " if bytes[23..26] == [0x9D, 0x01, 0x2A] => {
            let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
            let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
            Some(ImageDimensions {
                width: w,
                height: h,
            })
        }
        _ => None,
    }
}

fn inspect_jpeg_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        while i < bytes.len() && bytes[i] != 0xFF {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 {
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return Some(ImageDimensions { width, height });
        }
        i += seg_len;
    }
    None
}

fn inspect_ico_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 22 || bytes[0..4] != [0x00, 0x00, 0x01, 0x00] {
        return None;
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut best: Option<ImageDimensions> = None;
    for idx in 0..count.min(64) {
        let base = 6 + idx * 16;
        if base + 16 > bytes.len() {
            break;
        }
        let w = if bytes[base] == 0 {
            256
        } else {
            bytes[base] as u32
        };
        let h = if bytes[base + 1] == 0 {
            256
        } else {
            bytes[base + 1] as u32
        };
        if best.is_none_or(|b| w * h > b.width * b.height) {
            best = Some(ImageDimensions {
                width: w,
                height: h,
            });
        }
    }
    best
}

fn inspect_tiff_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 8 {
        return None;
    }
    let le = match &bytes[0..4] {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s = bytes.get(off..off + 2)?;
        Some(if le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = bytes.get(off..off + 4)?;
        Some(if le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    let ifd_off = read_u32(4)? as usize;
    let num_entries = read_u16(ifd_off)? as usize;
    let mut width = None;
    let mut height = None;
    for i in 0..num_entries.min(128) {
        let entry = ifd_off + 2 + i * 12;
        let tag = read_u16(entry)?;
        let field_type = read_u16(entry + 2)?;
        let val = match field_type {
            3 => read_u16(entry + 8)? as u32,
            4 => read_u32(entry + 8)?,
            _ => continue,
        };
        if tag == 256 {
            width = Some(val);
        } else if tag == 257 {
            height = Some(val);
        }
        if let (Some(w), Some(h)) = (width, height) {
            return Some(ImageDimensions {
                width: w,
                height: h,
            });
        }
    }
    None
}

fn inspect_svg_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    let head = &bytes[..bytes.len().min(4096)];
    let text = std::str::from_utf8(head).ok()?;
    let lower = text.to_ascii_lowercase();
    let start = lower.find("<svg")?;
    let end = lower[start..].find('>')? + start;
    let tag = &text[start..=end];

    let w = extract_xml_attr(tag, "width").and_then(parse_svg_px);
    let h = extract_xml_attr(tag, "height").and_then(parse_svg_px);
    if let (Some(width), Some(height)) = (w, h)
        && width > 0
        && height > 0
    {
        return Some(ImageDimensions { width, height });
    }

    let vb = extract_xml_attr(tag, "viewBox")?;
    let nums: Vec<f64> = vb
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        return Some(ImageDimensions {
            width: nums[2].round() as u32,
            height: nums[3].round() as u32,
        });
    }
    None
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower_tag = tag.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();
    let mut offset = 0usize;
    while let Some(pos) = lower_tag[offset..].find(&lower_name) {
        let abs = offset + pos;
        let prev_ok = abs == 0
            || lower_tag.as_bytes()[abs - 1].is_ascii_whitespace()
            || lower_tag.as_bytes()[abs - 1] == b'<';
        let after = abs + lower_name.len();
        if prev_ok && after < tag.len() {
            let rest = tag[after..].trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                let val_part = after_eq.trim_start();
                let quote = val_part.bytes().next()?;
                if quote == b'"' || quote == b'\'' {
                    let inner = &val_part[1..];
                    let close = inner.find(quote as char)?;
                    return Some(&inner[..close]);
                }
            }
        }
        offset = after;
    }
    None
}

fn parse_svg_px(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.ends_with('%') {
        return None;
    }
    let numeric = trimmed.strip_suffix("px").unwrap_or(trimmed).trim();
    let val = numeric.parse::<f64>().ok()?;
    if val.is_finite() && val > 0.0 && val <= u32::MAX as f64 {
        Some(val.round() as u32)
    } else {
        None
    }
}

/// Decodes UTF-8 (with optional BOM) or read-only UTF-16 LE/BE (with BOM) bytes for preview.
/// Rejects binary content containing NUL bytes in UTF-8 mode.
/// Returns `(normalized_lf_text, encoding_label, is_utf8_editable_encoding)`.
pub fn decode_preview_text_bytes(
    bytes: &[u8],
    truncated_tail: bool,
) -> Option<(String, &'static str, bool)> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let usable = rest.len() - (rest.len() % 2);
        let units = rest[..usable]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c));
        let text: String = char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect();
        if text.contains('\0') {
            return None;
        }
        return Some((text.replace("\r\n", "\n"), "UTF-16 LE（只读预览）", false));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let usable = rest.len() - (rest.len() % 2);
        let units = rest[..usable]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c));
        let text: String = char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect();
        if text.contains('\0') {
            return None;
        }
        return Some((text.replace("\r\n", "\n"), "UTF-16 BE（只读预览）", false));
    }

    let (has_bom, body) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (true, rest)
    } else {
        (false, bytes)
    };

    // Quick binary rejection: genuine UTF-8 text files should not contain NUL bytes.
    if body[..body.len().min(8192)].contains(&0) {
        return None;
    }

    let text = match std::str::from_utf8(body) {
        Ok(s) => s,
        Err(err) if truncated_tail && err.error_len().is_none() => {
            // Tail slice cut through a multi-byte UTF-8 character; trim back to the last valid char.
            std::str::from_utf8(&body[..err.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };

    if text.as_bytes().contains(&0) {
        return None;
    }

    let label = if has_bom { "UTF-8 BOM" } else { "UTF-8" };
    Some((text.replace("\r\n", "\n"), label, true))
}

/// Bounds preview text to `max_lines`, returning `(preview_text, shown_lines, total_lines, truncated)`.
pub fn truncate_preview_text(text: &str, max_lines: usize) -> (String, usize, usize, bool) {
    let mut total_lines = 0usize;
    let mut shown_lines = 0usize;
    let mut out = String::new();
    let mut truncated = false;

    for line in text.split('\n') {
        total_lines += 1;
        if shown_lines < max_lines {
            if shown_lines > 0 {
                out.push('\n');
            }
            out.push_str(line);
            shown_lines += 1;
        } else {
            truncated = true;
        }
    }
    if total_lines == 0 {
        total_lines = 1;
    }
    (out, shown_lines, total_lines, truncated)
}

/// RFC-4180 compliant bounded CSV/TSV parser for native table preview.
pub fn parse_delimited_table(text: &str, delimiter: char) -> TablePreviewData {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut total_records = 0usize;
    let mut truncated = false;

    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    let push_row = |records: &mut Vec<Vec<String>>,
                    total_records: &mut usize,
                    truncated: &mut bool,
                    row: &mut Vec<String>| {
        if row.len() == 1 && row[0].is_empty() {
            row.clear();
            return;
        }
        *total_records += 1;
        // Keep header + up to MAX_TABLE_PREVIEW_ROWS data rows.
        if records.len() <= MAX_TABLE_PREVIEW_ROWS {
            if row.len() > MAX_TABLE_PREVIEW_COLS {
                row.truncate(MAX_TABLE_PREVIEW_COLS);
                *truncated = true;
            }
            records.push(std::mem::take(row));
        } else {
            row.clear();
            *truncated = true;
        }
    };

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            current_row.push(std::mem::take(&mut field));
        } else if ch == '\n' {
            current_row.push(std::mem::take(&mut field));
            push_row(
                &mut records,
                &mut total_records,
                &mut truncated,
                &mut current_row,
            );
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            current_row.push(std::mem::take(&mut field));
            push_row(
                &mut records,
                &mut total_records,
                &mut truncated,
                &mut current_row,
            );
        } else {
            field.push(ch);
        }
    }

    if !field.is_empty() || !current_row.is_empty() {
        current_row.push(field);
        push_row(
            &mut records,
            &mut total_records,
            &mut truncated,
            &mut current_row,
        );
    }

    let headers = if !records.is_empty() {
        records.remove(0)
    } else {
        Vec::new()
    };
    let column_count = records.iter().map(Vec::len).fold(headers.len(), usize::max);
    let total_data_rows = total_records.saturating_sub(if headers.is_empty() { 0 } else { 1 });

    TablePreviewData {
        delimiter,
        headers,
        rows: records,
        total_rows: total_data_rows,
        column_count,
        truncated,
    }
}

/// Extracts `%PDF-x.y` version header from the beginning of a PDF file.
pub fn inspect_pdf_version(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"%PDF-") {
        return None;
    }
    let head = &bytes[5..bytes.len().min(16)];
    let ver: String = head
        .iter()
        .take_while(|&&b| b.is_ascii_digit() || b == b'.')
        .map(|&b| b as char)
        .collect();
    if ver.is_empty() {
        None
    } else {
        Some(format!("PDF {ver}"))
    }
}

/// Located ZIP End-of-Central-Directory metadata used for bounded central directory reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipEocdInfo {
    pub total_entries: usize,
    pub cd_size: u64,
    pub cd_offset: u64,
}

/// Searches the tail buffer of a `.zip` file (up to last 65,557 bytes) for the EOCD signature.
pub fn parse_zip_eocd(tail: &[u8]) -> Option<ZipEocdInfo> {
    const EOCD_SIG: &[u8; 4] = &[0x50, 0x4B, 0x05, 0x06];
    if tail.len() < 22 {
        return None;
    }
    let mut pos = tail.len() - 22;
    loop {
        if &tail[pos..pos + 4] == EOCD_SIG {
            let comment_len = u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]) as usize;
            if pos + 22 + comment_len == tail.len() {
                let total_entries = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]) as usize;
                let cd_size = u32::from_le_bytes([
                    tail[pos + 12],
                    tail[pos + 13],
                    tail[pos + 14],
                    tail[pos + 15],
                ]) as u64;
                let cd_offset = u32::from_le_bytes([
                    tail[pos + 16],
                    tail[pos + 17],
                    tail[pos + 18],
                    tail[pos + 19],
                ]) as u64;
                // ZIP64 sentinel values are handled explicitly by caller.
                if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
                    return None;
                }
                return Some(ZipEocdInfo {
                    total_entries,
                    cd_size,
                    cd_offset,
                });
            }
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
    }
    None
}

/// Parses bounded file entries from a ZIP central directory buffer (no decompression required).
pub fn parse_zip_central_directory(
    cd_bytes: &[u8],
    max_entries: usize,
) -> (Vec<ArchiveEntrySummary>, usize, bool) {
    const CD_SIG: &[u8; 4] = &[0x50, 0x4B, 0x01, 0x02];
    let mut entries = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    let mut offset = 0usize;

    while offset + 46 <= cd_bytes.len() {
        if &cd_bytes[offset..offset + 4] != CD_SIG {
            break;
        }
        let uncompressed = u32::from_le_bytes([
            cd_bytes[offset + 24],
            cd_bytes[offset + 25],
            cd_bytes[offset + 26],
            cd_bytes[offset + 27],
        ]) as u64;
        let name_len = u16::from_le_bytes([cd_bytes[offset + 28], cd_bytes[offset + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd_bytes[offset + 30], cd_bytes[offset + 31]]) as usize;
        let comment_len =
            u16::from_le_bytes([cd_bytes[offset + 32], cd_bytes[offset + 33]]) as usize;

        let name_start = offset + 46;
        let name_end = name_start.saturating_add(name_len);
        let next_offset = name_end
            .saturating_add(extra_len)
            .saturating_add(comment_len);
        if next_offset > cd_bytes.len() {
            break;
        }

        total += 1;
        if entries.len() < max_entries {
            let path = String::from_utf8_lossy(&cd_bytes[name_start..name_end]).into_owned();
            let is_dir = path.ends_with('/');
            entries.push(ArchiveEntrySummary {
                path,
                uncompressed_bytes: uncompressed,
                is_dir,
            });
        } else {
            truncated = true;
        }
        offset = next_offset;
    }

    (entries, total, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrips_all_byte_values_and_padding_lengths() {
        let all_bytes: Vec<u8> = (0u8..=255u8).collect();
        for sample in [
            &[][..],
            &[0x00][..],
            &[0x89, b'P'][..],
            &[0x89, b'P', b'N'][..],
            &all_bytes[..],
        ] {
            let encoded = serde_base64::encode(sample);
            let decoded = serde_base64::decode(&encoded).unwrap();
            assert_eq!(decoded.as_slice(), sample);
        }
        assert!(serde_base64::decode("abc").is_err());
        assert!(serde_base64::decode("ab=a").is_err());
        assert!(serde_base64::decode("@@@@").is_err());
    }

    #[test]
    fn detects_image_magic_bytes_and_dimensions() {
        // Minimal 1x1 PNG
        let tiny_png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x01, 0x40, 0x00, 0x00, 0x00, 0xF0, 0x08, 0x06,
        ];
        assert_eq!(
            detect_image_format_from_bytes_and_path(tiny_png, "renamed.bin"),
            Some(LocalImageFormat::Png)
        );
        assert_eq!(
            inspect_image_dimensions(LocalImageFormat::Png, tiny_png),
            Some(ImageDimensions {
                width: 320,
                height: 240
            })
        );

        let gif_hdr = b"GIF89a\x20\x01\x10\x00";
        assert_eq!(
            detect_image_format_from_bytes_and_path(gif_hdr, "anim.gif"),
            Some(LocalImageFormat::Gif)
        );
        assert_eq!(
            inspect_image_dimensions(LocalImageFormat::Gif, gif_hdr),
            Some(ImageDimensions {
                width: 288,
                height: 16
            })
        );

        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 64"><rect/></svg>"#;
        assert_eq!(
            detect_image_format_from_bytes_and_path(svg, "mark.svg"),
            Some(LocalImageFormat::Svg)
        );
        assert_eq!(
            inspect_image_dimensions(LocalImageFormat::Svg, svg),
            Some(ImageDimensions {
                width: 128,
                height: 64
            })
        );
    }

    #[test]
    fn blocks_oversized_image_dimensions_as_decompression_bomb() {
        assert!(
            validate_image_dimensions(Some(ImageDimensions {
                width: 4096,
                height: 2160
            }))
            .is_ok()
        );
        assert!(
            validate_image_dimensions(Some(ImageDimensions {
                width: 20_000,
                height: 20_000
            }))
            .is_err()
        );
    }

    #[test]
    fn parses_rfc4180_csv_and_caps_rows() {
        let csv = "name,role,note\r\nAlice,\"Engineer, Core\",\"uses \"\"Rust\"\"\"\r\nBob,Designer,plain\r\n\r\n";
        let table = parse_delimited_table(csv, ',');
        assert_eq!(table.headers, vec!["name", "role", "note"]);
        assert_eq!(table.total_rows, 2);
        assert_eq!(table.column_count, 3);
        assert!(!table.truncated);
        assert_eq!(
            table.rows[0],
            vec!["Alice", "Engineer, Core", "uses \"Rust\""]
        );
        assert_eq!(table.rows[1], vec!["Bob", "Designer", "plain"]);
    }

    #[test]
    fn decodes_utf16_le_readonly_and_rejects_binary_nul_bytes() {
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for unit in "笺织\r\nOK".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let (text, enc, editable) = decode_preview_text_bytes(&utf16, false).unwrap();
        assert_eq!(text, "笺织\nOK");
        assert!(enc.contains("UTF-16 LE"));
        assert!(!editable);

        let binary = [0x89, b'P', b'N', b'G', 0x00, 0xFF];
        assert!(decode_preview_text_bytes(&binary, false).is_none());
    }

    #[test]
    fn refuses_system_open_on_executables_and_scripts() {
        assert!(can_open_with_system("assets/logo.png"));
        assert!(can_open_with_system("docs/manual.pdf"));
        assert!(can_open_with_system("data/report.csv"));
        assert!(!can_open_with_system("scripts/install.ps1"));
        assert!(!can_open_with_system("tools/run.bat"));
        assert!(!can_open_with_system("bin/payload.exe"));
        assert!(!can_open_with_system("shortcut.lnk"));
    }

    #[test]
    fn parses_jpeg_webp_bmp_ico_and_zip_headers_safely() {
        // Minimal JPEG with APP0 + SOF0 (640 x 480)
        let jpeg: &[u8] = &[
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01,
            0xE0, 0x02, 0x80, 0x03, 0x01, 0x11, 0x00, 0xFF, 0xD9,
        ];
        assert_eq!(
            inspect_image_dimensions(LocalImageFormat::Jpeg, jpeg),
            Some(ImageDimensions {
                width: 640,
                height: 480
            })
        );

        // Minimal WebP VP8X (1024 x 768 => stored as w-1=1023=0x0003FF, h-1=767=0x0002FF)
        let mut webp = vec![0u8; 30];
        webp[0..4].copy_from_slice(b"RIFF");
        webp[8..12].copy_from_slice(b"WEBP");
        webp[12..16].copy_from_slice(b"VP8X");
        webp[24..27].copy_from_slice(&[0xFF, 0x03, 0x00]);
        webp[27..30].copy_from_slice(&[0xFF, 0x02, 0x00]);
        assert_eq!(
            inspect_image_dimensions(LocalImageFormat::Webp, &webp),
            Some(ImageDimensions {
                width: 1024,
                height: 768
            })
        );

        // Minimal ICO with 16x16 and 256x256 (0 means 256)
        let mut ico = vec![0u8; 6 + 32];
        ico[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0x00]);
        ico[4..6].copy_from_slice(&2u16.to_le_bytes());
        ico[6] = 16;
        ico[7] = 16;
        ico[22] = 0;
        ico[23] = 0;
        assert_eq!(
            inspect_image_dimensions(LocalImageFormat::Ico, &ico),
            Some(ImageDimensions {
                width: 256,
                height: 256
            })
        );

        // Synthetic minimal ZIP central directory + EOCD with 2 entries
        let mut cd = Vec::new();
        for (name, size) in [("docs/", 0u32), ("docs/readme.txt", 42u32)] {
            cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
            cd.extend_from_slice(&[0u8; 20]);
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&[0u8; 12]);
            cd.extend_from_slice(name.as_bytes());
        }
        let mut eocd = Vec::new();
        eocd.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        eocd.extend_from_slice(&[0u8; 6]);
        eocd.extend_from_slice(&2u16.to_le_bytes());
        eocd.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        eocd.extend_from_slice(&0u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());

        let parsed_eocd = parse_zip_eocd(&eocd).unwrap();
        assert_eq!(parsed_eocd.total_entries, 2);
        let (entries, total, truncated) = parse_zip_central_directory(&cd, 10);
        assert_eq!(total, 2);
        assert!(!truncated);
        assert!(entries[0].is_dir);
        assert_eq!(entries[1].path, "docs/readme.txt");
        assert_eq!(entries[1].uncompressed_bytes, 42);
    }

    #[test]
    fn handles_utf8_multibyte_tail_truncation_cleanly() {
        let s = "笺织预览";
        // Cut right inside the last 3-byte Chinese character ('览')
        let cut = &s.as_bytes()[..s.len() - 1];
        assert!(decode_preview_text_bytes(cut, false).is_none());
        let (decoded, enc, editable) = decode_preview_text_bytes(cut, true).unwrap();
        assert_eq!(decoded, "笺织预");
        assert_eq!(enc, "UTF-8");
        assert!(editable);

        let (shown, shown_lines, total_lines, truncated) =
            truncate_preview_text("a\nb\nc\nd\ne", 3);
        assert_eq!(shown, "a\nb\nc");
        assert_eq!(shown_lines, 3);
        assert_eq!(total_lines, 5);
        assert!(truncated);
    }
}
