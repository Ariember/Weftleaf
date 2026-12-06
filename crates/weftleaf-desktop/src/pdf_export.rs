//! Native PDF export workflow and modal dialog for `weftleaf-desktop`.
//!
//! Snapshots the target Markdown note (active live buffer, inactive tab cache, or daemon disk
//! content), gathers local and cached/allowed remote images asynchronously, renders via
//! `weftleaf-markdown::pdf` + `weftleaf-pdf` off the UI thread, and atomically writes the
//! resulting PDF 1.7 file to the user-selected path.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FontWeight, Image, ImageFormat, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use weftleaf_core::{
    LocalImageFormat, VaultId, inspect_image_dimensions, is_image_path, is_markdown_path,
};
use weftleaf_markdown::{
    MarkdownDocument, MarkdownTheme, MermaidDisplayMode, PdfExportOptions, PdfExportSummary,
    PdfImageAsset, PdfMargins, PdfOrientation, PdfPageSize, export_markdown_to_pdf,
};
use weftleaf_pdf::{DocumentMetadata, FontBook};

use crate::icons::{WeftleafIcon, sized_icon};
use crate::inline_edit::note_file_stem;
use crate::preview::{ImageKey, compute_display_title};
use crate::remote_image::validate_remote_url;
use crate::tabs::{TabId, TabTarget};
use crate::theme::{WeftleafPalette, radius, resolve_mono_font, resolve_text_font, ui_rem};
use crate::ui::elevation;
use crate::view_models::ActiveOverlay;
use crate::views::WeftleafApp;

/// Maximum number of local/remote images fetched per PDF export to stay strictly bounded.
const MAX_EXPORT_IMAGES: usize = 64;
/// Maximum total pixel count accepted by `weftleaf-pdf` (16 megapixels).
/// Larger preview images (up to 64 MP) are downsampled cleanly before embedding.
const MAX_PDF_IMAGE_PIXELS: u64 = 16_000_000;
/// Supersampling scale when rasterizing external SVG images into PDF RGBA bitmaps.
const SVG_RASTER_SCALE: f32 = 2.0;
/// Maximum edge length (pixels) for a rasterized external SVG image.
const SVG_MAX_SIDE_PX: u32 = 2048;

/// Theme mode override for PDF export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfThemeChoice {
    /// Follow the active preview theme preset and light/dark mode identically.
    #[default]
    FollowPreview,
    /// Force the scholarly light paper palette.
    Light,
    /// Force the deep charcoal dark palette.
    Dark,
}

impl PdfThemeChoice {
    pub const ALL: &'static [Self] = &[Self::FollowPreview, Self::Light, Self::Dark];

    pub const fn label(self) -> &'static str {
        match self {
            Self::FollowPreview => "跟随当前预览",
            Self::Light => "浅色纸感",
            Self::Dark => "深炭暗色",
        }
    }
}

/// Session-remembered PDF export preferences.
#[derive(Debug, Clone)]
pub struct PdfExportPrefs {
    pub page_size: PdfPageSize,
    pub orientation: PdfOrientation,
    pub margins: PdfMargins,
    pub theme_choice: PdfThemeChoice,
    pub scale_percent: u16,
    pub include_title: bool,
    pub show_frontmatter: bool,
    pub show_page_numbers: bool,
    pub include_outlines: bool,
    pub show_code_line_numbers: bool,
}

impl Default for PdfExportPrefs {
    fn default() -> Self {
        Self {
            page_size: PdfPageSize::A4,
            orientation: PdfOrientation::Portrait,
            margins: PdfMargins::Normal,
            theme_choice: PdfThemeChoice::FollowPreview,
            scale_percent: 100,
            include_title: true,
            show_frontmatter: true,
            show_page_numbers: true,
            include_outlines: true,
            show_code_line_numbers: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PdfExportCompleted {
    pub output_path: PathBuf,
    pub summary: PdfExportSummary,
}

#[derive(Debug, Clone)]
pub struct PdfExportConflict {
    pub target_path: PathBuf,
    pub keep_both_path: PathBuf,
}

/// Active state of the PDF export modal dialog (stored inside [`ActiveOverlay::ExportPdf`]).
#[derive(Debug, Clone)]
pub struct PdfExportDialogState {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub tab_id: Option<TabId>,
    pub mermaid_mode: MermaidDisplayMode,
    pub active_job_id: Option<u64>,
    pub picking_path: bool,
    pub pending_conflict: Option<PdfExportConflict>,
    pub exporting: bool,
    pub error: Option<String>,
    pub completed: Option<PdfExportCompleted>,
}

/// Process-wide cached system font index so subsequent exports skip scanning `%WINDIR%\Fonts`.
fn shared_system_font_book() -> Result<Arc<FontBook>, String> {
    static CACHE: OnceLock<Result<Arc<FontBook>, String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            FontBook::system()
                .map(Arc::new)
                .map_err(|err| format!("加载系统字体失败：{err}"))
        })
        .clone()
}

/// Process-wide cached `usvg::fontdb` for rendering `<text>` inside external SVG images.
fn shared_svg_fontdb() -> Arc<resvg::usvg::fontdb::Database> {
    static CACHE: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }))
}

/// Ensures the destination file path carries a `.pdf` extension.
pub(crate) fn ensure_pdf_extension(path: PathBuf) -> PathBuf {
    let has_pdf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    if has_pdf {
        path
    } else {
        let mut os = path.into_os_string();
        os.push(".pdf");
        PathBuf::from(os)
    }
}

/// Returns `true` if any filesystem entry (including broken symlinks) already exists at `path`.
pub(crate) fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Splits a trailing `" (N)"` suffix from a file stem so `"report (1)"` increments to
/// `"report (2)"` instead of `"report (1) (1)"`.
fn split_numeric_copy_suffix(stem: &str) -> (&str, u32) {
    if let Some(without_close) = stem.strip_suffix(')')
        && let Some((base, num_str)) = without_close.rsplit_once(" (")
        && !base.is_empty()
        && !num_str.is_empty()
        && num_str.bytes().all(|b| b.is_ascii_digit())
        && let Ok(n) = num_str.parse::<u32>()
        && n > 0
    {
        return (base, n);
    }
    (stem, 0)
}

/// Computes a non-colliding sibling `.pdf` path for "两者都保留" (Keep Both), e.g.
/// `report.pdf` -> `report (1).pdf`, `report (1).pdf` -> `report (2).pdf`.
pub(crate) fn next_available_pdf_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("pdf");
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("export");
    let (base_stem, start_num) = split_numeric_copy_suffix(raw_stem);

    for offset in 1..=10_000u32 {
        let index = start_num.saturating_add(offset);
        let candidate = parent.join(format!("{base_stem} ({index}).{ext}"));
        if !path_exists(&candidate) {
            return candidate;
        }
    }

    let fallback = format!(
        "{base_stem} ({}).{ext}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1)
    );
    parent.join(fallback)
}

/// Native Windows Save File dialog invoked on a dedicated STA thread WITHOUT `OFN_OVERWRITEPROMPT`
/// and WITHOUT cross-thread `hwndOwner`.
///
/// Avoiding `OFN_OVERWRITEPROMPT` with a cross-thread owner HWND prevents Windows's nested
/// "Confirm Save As" TaskDialog from deadlocking GPUI's main window message loop, and lets
/// Weftleaf show its own Overwrite / Keep Both / Cancel confirmation modal.
#[cfg(windows)]
mod win_save_dialog {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const S_OK: i32 = 0;
    const S_FALSE: i32 = 1;

    const OFN_HIDEREADONLY: u32 = 0x0000_0004;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: isize,
        h_instance: isize,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: usize,
        lp_template_name: *const u16,
        pv_reserved: *mut core::ffi::c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut core::ffi::c_void, dw_coinit: u32) -> i32;
        fn CoUninitialize();
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init_sta() -> Self {
            // SAFETY: Standard Win32 COM initialization on a dedicated dialog thread.
            let hr = unsafe {
                CoInitializeEx(
                    core::ptr::null_mut(),
                    COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
                )
            };
            Self {
                should_uninit: hr == S_OK || hr == S_FALSE,
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Paired with a successful `CoInitializeEx` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn encode_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn normalize_initial_dir_wide(dir: &Path) -> Option<Vec<u16>> {
        if dir.as_os_str().is_empty() {
            return None;
        }
        let raw = dir.to_string_lossy();
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        if stripped.is_empty() {
            return None;
        }
        Some(stripped.encode_utf16().chain(Some(0)).collect())
    }

    fn show_save_dialog_blocking(
        initial_dir: &Path,
        suggested_name: &str,
    ) -> Result<Option<PathBuf>, String> {
        let _com = ComGuard::init_sta();

        const MAX_PATH_BUF: usize = 32_768;
        let mut file_buf = vec![0u16; MAX_PATH_BUF];
        let suggested_wide: Vec<u16> = Path::new(suggested_name)
            .as_os_str()
            .encode_wide()
            .take(MAX_PATH_BUF - 1)
            .collect();
        file_buf[..suggested_wide.len()].copy_from_slice(&suggested_wide);

        let filter: Vec<u16> = "PDF 文档 (*.pdf)\0*.pdf\0所有文件 (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
        let def_ext = encode_wide_nul("pdf");
        let title = encode_wide_nul("导出为 PDF");
        let initial_dir_wide = normalize_initial_dir_wide(initial_dir);

        let mut ofn = OpenFileNameW {
            l_struct_size: core::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: 0,
            h_instance: 0,
            lpstr_filter: filter.as_ptr(),
            lpstr_custom_filter: core::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: core::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: initial_dir_wide
                .as_ref()
                .map_or(core::ptr::null(), Vec::as_ptr),
            lpstr_title: title.as_ptr(),
            flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: def_ext.as_ptr(),
            l_cust_data: 0,
            lpfn_hook: 0,
            lp_template_name: core::ptr::null(),
            pv_reserved: core::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };

        // SAFETY: All pointers in `ofn` remain valid and pinned in local Vecs across the call.
        let accepted = unsafe { GetSaveFileNameW(&mut ofn) };
        if accepted != 0 {
            let len = file_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(file_buf.len());
            if len == 0 {
                return Ok(None);
            }
            return Ok(Some(PathBuf::from(OsString::from_wide(&file_buf[..len]))));
        }

        // SAFETY: Reads the last common-dialog error for this thread.
        let err_code = unsafe { CommDlgExtendedError() };
        if err_code == 0 {
            Ok(None)
        } else {
            Err(format!("打开保存对话框失败（错误码 0x{err_code:04x}）"))
        }
    }

    pub(super) fn prompt_pdf_save_path(
        initial_dir: PathBuf,
        suggested_name: String,
    ) -> tokio::sync::oneshot::Receiver<Result<Option<PathBuf>, String>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let spawn_res = std::thread::Builder::new()
            .name("weftleaf-pdf-save-dialog".into())
            .spawn(move || {
                let outcome = show_save_dialog_blocking(&initial_dir, &suggested_name);
                let _ = tx.send(outcome);
            });
        if let Err(err) = spawn_res {
            let (err_tx, err_rx) = tokio::sync::oneshot::channel();
            let _ = err_tx.send(Err(format!("无法启动保存对话框线程：{err}")));
            return err_rx;
        }
        rx
    }
}

/// Suggests a Windows-safe default PDF file name for a vault-relative note path.
pub(crate) fn suggested_pdf_filename(relative_path: &str) -> String {
    let stem = note_file_stem(relative_path);
    let cleaned: String = stem
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        "未命名笔记.pdf".to_string()
    } else {
        format!("{trimmed}.pdf")
    }
}

/// Raw encoded image payload transferred to the background PDF thread without UI-thread copies.
enum RawImagePayload {
    Owned(Vec<u8>),
    Cached(Arc<Image>),
}

impl RawImagePayload {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes.as_slice(),
            Self::Cached(image) => image.bytes(),
        }
    }

    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Cached(image) => image.bytes().to_vec(),
        }
    }
}

/// Pending image entry collected asynchronously before background decoding.
enum CollectedImage {
    Encoded {
        format: LocalImageFormat,
        payload: RawImagePayload,
        fallback_title: String,
    },
    Notice {
        title: String,
        subtitle: String,
    },
}

/// Converts raw image bytes (local or remote) into a [`PdfImageAsset`].
#[cfg(test)]
pub(crate) fn decode_bytes_to_pdf_asset(
    format: LocalImageFormat,
    bytes: Vec<u8>,
    fallback_title: &str,
) -> PdfImageAsset {
    decode_payload_to_pdf_asset(format, RawImagePayload::Owned(bytes), fallback_title)
}

fn decode_payload_to_pdf_asset(
    format: LocalImageFormat,
    payload: RawImagePayload,
    fallback_title: &str,
) -> PdfImageAsset {
    match format {
        LocalImageFormat::Jpeg => {
            if let Some(dims) = inspect_image_dimensions(LocalImageFormat::Jpeg, payload.as_slice())
                && dims.width > 0
                && dims.height > 0
            {
                if u64::from(dims.width).saturating_mul(u64::from(dims.height))
                    <= MAX_PDF_IMAGE_PIXELS
                {
                    return PdfImageAsset::Jpeg {
                        bytes: payload.into_vec(),
                        width: dims.width,
                        height: dims.height,
                    };
                }
                // Oversized JPEG (>16 MP): decode and downsample to stay within PDF pixel limits.
                return decode_raster_to_rgba(
                    payload.as_slice(),
                    image::ImageFormat::Jpeg,
                    fallback_title,
                );
            }
            PdfImageAsset::Notice {
                title: fallback_title.to_string(),
                subtitle: "JPEG 图片尺寸信息无效，已跳过嵌入".to_string(),
            }
        }
        LocalImageFormat::Png => {
            decode_raster_to_rgba(payload.as_slice(), image::ImageFormat::Png, fallback_title)
        }
        LocalImageFormat::Bmp => {
            decode_raster_to_rgba(payload.as_slice(), image::ImageFormat::Bmp, fallback_title)
        }
        LocalImageFormat::Gif => {
            decode_raster_to_rgba(payload.as_slice(), image::ImageFormat::Gif, fallback_title)
        }
        LocalImageFormat::Webp => {
            decode_raster_to_rgba(payload.as_slice(), image::ImageFormat::WebP, fallback_title)
        }
        LocalImageFormat::Tiff => {
            decode_raster_to_rgba(payload.as_slice(), image::ImageFormat::Tiff, fallback_title)
        }
        LocalImageFormat::Ico => {
            decode_raster_to_rgba(payload.as_slice(), image::ImageFormat::Ico, fallback_title)
        }
        LocalImageFormat::Svg => decode_svg_to_rgba(payload.as_slice(), fallback_title),
    }
}

fn downsample_dimensions_if_needed(width: u32, height: u32) -> Option<(u32, u32)> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels <= MAX_PDF_IMAGE_PIXELS {
        return None;
    }
    let scale = (MAX_PDF_IMAGE_PIXELS as f64 / pixels as f64).sqrt() * 0.99;
    let new_w = ((width as f64 * scale).floor() as u32).max(1);
    let new_h = ((height as f64 * scale).floor() as u32).max(1);
    Some((new_w, new_h))
}

fn decode_raster_to_rgba(
    bytes: &[u8],
    fmt: image::ImageFormat,
    fallback_title: &str,
) -> PdfImageAsset {
    match image::load_from_memory_with_format(bytes, fmt) {
        Ok(img) => {
            let (width, height) = (img.width(), img.height());
            if width == 0 || height == 0 {
                return PdfImageAsset::Notice {
                    title: fallback_title.to_string(),
                    subtitle: "图片尺寸为空".to_string(),
                };
            }
            let img = if let Some((new_w, new_h)) = downsample_dimensions_if_needed(width, height) {
                img.resize_exact(new_w, new_h, image::imageops::FilterType::Triangle)
            } else {
                img
            };
            let rgba = img.to_rgba8();
            let (out_w, out_h) = rgba.dimensions();
            PdfImageAsset::Rgba {
                pixels: rgba.into_raw(),
                width: out_w,
                height: out_h,
            }
        }
        Err(err) => PdfImageAsset::Notice {
            title: fallback_title.to_string(),
            subtitle: format!("图片解码失败：{err}"),
        },
    }
}

fn decode_svg_to_rgba(bytes: &[u8], fallback_title: &str) -> PdfImageAsset {
    let mut opt = resvg::usvg::Options {
        resources_dir: None,
        fontdb: shared_svg_fontdb(),
        ..resvg::usvg::Options::default()
    };
    // Never allow untrusted SVG files to read arbitrary local paths via <image href="...">.
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);

    let tree = match resvg::usvg::Tree::from_data(bytes, &opt) {
        Ok(tree) => tree,
        Err(err) => {
            return PdfImageAsset::Notice {
                title: fallback_title.to_string(),
                subtitle: format!("SVG 解析失败：{err}"),
            };
        }
    };

    let size = tree.size();
    let src_w = size.width();
    let src_h = size.height();
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return PdfImageAsset::Notice {
            title: fallback_title.to_string(),
            subtitle: "SVG 尺寸为空".to_string(),
        };
    }

    let max_side = src_w.max(src_h);
    let scale = if max_side * SVG_RASTER_SCALE > SVG_MAX_SIDE_PX as f32 {
        (SVG_MAX_SIDE_PX as f32 / max_side).max(0.05)
    } else {
        SVG_RASTER_SCALE
    };
    let mut px_w = (src_w * scale).ceil().max(1.0) as u32;
    let mut px_h = (src_h * scale).ceil().max(1.0) as u32;
    if let Some((dw, dh)) = downsample_dimensions_if_needed(px_w, px_h) {
        px_w = dw;
        px_h = dh;
    }

    let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(px_w, px_h) else {
        return PdfImageAsset::Notice {
            title: fallback_title.to_string(),
            subtitle: "SVG 位图缓冲区分配失败".to_string(),
        };
    };

    let sx = px_w as f32 / src_w;
    let sy = px_h as f32 / src_h;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(sx, sy),
        &mut pixmap.as_mut(),
    );

    // `tiny_skia::Pixmap` stores premultiplied RGBA; `weftleaf-pdf` expects straight alpha RGBA.
    let mut straight = Vec::with_capacity((px_w as usize) * (px_h as usize) * 4);
    for px_pre in pixmap.pixels() {
        let c = px_pre.demultiply();
        straight.push(c.red());
        straight.push(c.green());
        straight.push(c.blue());
        straight.push(c.alpha());
    }

    PdfImageAsset::Rgba {
        pixels: straight,
        width: px_w,
        height: px_h,
    }
}

fn gpui_format_to_local(fmt: ImageFormat) -> Option<LocalImageFormat> {
    match fmt {
        ImageFormat::Png => Some(LocalImageFormat::Png),
        ImageFormat::Jpeg => Some(LocalImageFormat::Jpeg),
        ImageFormat::Gif => Some(LocalImageFormat::Gif),
        ImageFormat::Webp => Some(LocalImageFormat::Webp),
        ImageFormat::Bmp => Some(LocalImageFormat::Bmp),
        ImageFormat::Svg => Some(LocalImageFormat::Svg),
        ImageFormat::Ico => Some(LocalImageFormat::Ico),
        ImageFormat::Tiff => Some(LocalImageFormat::Tiff),
        _ => None,
    }
}

/// Writes PDF bytes via a sibling temporary file and atomically commits to `dest`.
///
/// Returns `Ok(None)` without touching `dest` if `cancel` is signalled before commit.
fn write_pdf_atomically<F>(
    dest: &Path,
    allow_overwrite: bool,
    cancel: &AtomicBool,
    write_fn: F,
) -> Result<Option<PdfExportSummary>, String>
where
    F: FnOnce(&mut BufWriter<File>) -> weftleaf_pdf::Result<PdfExportSummary>,
{
    static SEQ: AtomicU64 = AtomicU64::new(1);

    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }

    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "导出路径缺少目标目录".to_string())?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|err| format!("无法创建目标目录：{err}"))?;
    }
    if !allow_overwrite && dest.exists() {
        return Err("目标 PDF 文件已存在且未确认覆盖".to_string());
    }

    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("export.pdf");
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{file_name}.weftleaf-pdf.{}.{seq}.tmp",
        std::process::id()
    ));

    let result = (|| -> Result<Option<PdfExportSummary>, String> {
        let file =
            File::create(&tmp_path).map_err(|err| format!("无法创建临时 PDF 文件：{err}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let summary = write_fn(&mut writer).map_err(|err| format!("PDF 生成失败：{err}"))?;
        let file = writer
            .into_inner()
            .map_err(|err| format!("写入 PDF 缓冲区失败：{}", err.error()))?;
        file.sync_all()
            .map_err(|err| format!("刷新 PDF 文件到磁盘失败：{err}"))?;
        drop(file);

        if cancel.load(Ordering::Acquire) {
            let _ = fs::remove_file(&tmp_path);
            return Ok(None);
        }

        replace_file_atomically(&tmp_path, dest, allow_overwrite)?;
        Ok(Some(summary))
    })();

    if matches!(result, Err(_) | Ok(None)) {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn replace_file_atomically(tmp: &Path, dest: &Path, allow_overwrite: bool) -> Result<(), String> {
    if !allow_overwrite && dest.exists() {
        return Err("目标 PDF 文件已存在且未确认覆盖".to_string());
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };

        let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst_w: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
        let flags = if allow_overwrite {
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        } else {
            MOVEFILE_WRITE_THROUGH
        };
        // SAFETY: Both pointers are valid null-terminated UTF-16 buffers for the call duration.
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), flags) };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if !allow_overwrite {
            return Err(format!("保存 PDF 失败（目标文件可能已存在）：{err}"));
        }
        Err(format!(
            "替换目标 PDF 失败（文件可能正被其他 PDF 阅读器占用）：{err}"
        ))
    }

    #[cfg(not(windows))]
    {
        if !allow_overwrite {
            fs::hard_link(tmp, dest)
                .map_err(|err| format!("保存 PDF 失败（目标文件可能已存在）：{err}"))?;
            let _ = fs::remove_file(tmp);
            return Ok(());
        }
        fs::rename(tmp, dest).map_err(|err| format!("保存 PDF 失败：{err}"))
    }
}

/// Snapshot of everything needed to run the PDF export entirely off the UI thread.
struct ExportJobInput {
    job_id: u64,
    cancel: Arc<AtomicBool>,
    vault_id: VaultId,
    relative_path: String,
    markdown_source: Option<String>,
    theme: MarkdownTheme,
    prefs: PdfExportPrefs,
    mermaid_mode: MermaidDisplayMode,
    auto_remote: bool,
    cached_images: HashMap<ImageKey, Arc<Image>>,
    output_path: PathBuf,
    allow_overwrite: bool,
}

impl WeftleafApp {
    /// Opens the PDF export modal for the currently active Markdown note.
    pub(crate) fn open_export_pdf_for_active_note(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.as_ref() else {
            self.info_notice = Some("当前没有可导出的 Markdown 笔记".to_string());
            cx.notify();
            return;
        };
        let vault_id = session.vault_id;
        let relative_path = session.relative_path.clone();
        let tab_id = self.tabs.active_id();
        let mermaid_mode = self.mermaid_preview_mode;
        self.open_export_pdf_dialog(vault_id, relative_path, tab_id, mermaid_mode, window, cx);
    }

    /// Opens the PDF export modal for a specific workspace tab (supports inactive tabs!).
    pub(crate) fn open_export_pdf_for_tab(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.tabs().iter().find(|t| t.id == tab_id).cloned() else {
            return;
        };
        let TabTarget::Note { relative_path } = tab.target else {
            self.info_notice = Some("仅 Markdown 笔记支持导出为 PDF".to_string());
            cx.notify();
            return;
        };
        let Some(vault_id) = tab
            .session
            .as_ref()
            .map(|s| s.vault_id)
            .or_else(|| self.vault.as_ref().map(|v| v.vault_id))
        else {
            return;
        };
        let mermaid_mode = if self.tabs.active_id() == Some(tab_id) {
            self.mermaid_preview_mode
        } else {
            tab.mermaid_preview_mode
        };
        self.open_export_pdf_dialog(
            vault_id,
            relative_path,
            Some(tab_id),
            mermaid_mode,
            window,
            cx,
        );
    }

    /// Opens the PDF export modal for any vault-relative Markdown note (e.g. from sidebar menu).
    pub(crate) fn open_export_pdf_for_path(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_markdown_path(&relative_path) {
            self.info_notice = Some("仅 Markdown 笔记支持导出为 PDF".to_string());
            cx.notify();
            return;
        }
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let tab_id = self
            .tabs
            .tabs()
            .iter()
            .find(|t| t.target.matches_path(&relative_path))
            .map(|t| t.id);
        let mermaid_mode = tab_id
            .and_then(|id| {
                if self.tabs.active_id() == Some(id) {
                    Some(self.mermaid_preview_mode)
                } else {
                    self.tabs
                        .tabs()
                        .iter()
                        .find(|t| t.id == id)
                        .map(|t| t.mermaid_preview_mode)
                }
            })
            .unwrap_or(self.mermaid_preview_mode);
        self.open_export_pdf_dialog(vault_id, relative_path, tab_id, mermaid_mode, window, cx);
    }

    /// Cooperatively cancels any in-flight PDF export job so it neither overwrites files nor
    /// mutates a newly opened overlay.
    pub(crate) fn cancel_active_pdf_export(&mut self) {
        if let Some(cancel) = self.pdf_export_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    fn open_export_pdf_dialog(
        &mut self,
        vault_id: VaultId,
        relative_path: String,
        tab_id: Option<TabId>,
        mermaid_mode: MermaidDisplayMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_active_pdf_export();
        self.close_inline_block_edit(window, cx);
        self.commit_inline_title_edit(false, window, cx);
        self.pdf_export_prefs.show_code_line_numbers = self.user_config.preview_code_line_numbers;
        self.active_overlay = Some(ActiveOverlay::ExportPdf(PdfExportDialogState {
            vault_id,
            relative_path,
            tab_id,
            mermaid_mode,
            active_job_id: None,
            picking_path: false,
            pending_conflict: None,
            exporting: false,
            error: None,
            completed: None,
        }));
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Builds a [`MarkdownTheme`] matching the in-app preview for the requested PDF theme choice.
    fn build_pdf_markdown_theme(
        &self,
        choice: PdfThemeChoice,
        cx: &gpui_kit::App,
    ) -> MarkdownTheme {
        let palette = match choice {
            PdfThemeChoice::FollowPreview => self.palette,
            PdfThemeChoice::Light => WeftleafPalette::for_preset(self.theme_preset, false),
            PdfThemeChoice::Dark => WeftleafPalette::for_preset(self.theme_preset, true),
        };
        let body_font = resolve_text_font(&self.user_config, cx);
        let mono_font = resolve_mono_font(&self.user_config, cx);
        let mut md_theme = MarkdownTheme::for_dark(palette.is_dark)
            .with_bg(palette.panel_bg)
            .with_body_font_family(body_font)
            .with_mono_font_family(mono_font)
            .with_base_font_size(self.user_config.preview_font_size)
            .with_max_reading_width(self.user_config.preview_max_width)
            .with_code_line_numbers(self.pdf_export_prefs.show_code_line_numbers);
        md_theme.line_height_ratio = self.user_config.preview_line_height;
        md_theme.link = palette.accent;
        md_theme.link_hover = palette.accent;
        md_theme.link_underline = palette.accent.opacity(0.45);
        md_theme.wikilink_hover_bg = palette.accent_soft;
        md_theme.blockquote_bar = palette.accent.opacity(0.65);
        md_theme
    }

    /// Prompts for a destination `.pdf` path and either opens the conflict resolution modal
    /// (Overwrite / Keep Both / Cancel) when a file already exists, or starts exporting immediately.
    pub(crate) fn trigger_pdf_export_save(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(ActiveOverlay::ExportPdf(dialog)) = self.active_overlay.as_mut() else {
            return;
        };
        if dialog.exporting || dialog.picking_path {
            return;
        }
        dialog.picking_path = true;
        dialog.pending_conflict = None;
        dialog.error = None;
        let target_vault_id = dialog.vault_id;
        let relative_path = dialog.relative_path.clone();
        cx.notify();

        let initial_dir = self
            .pdf_last_export_dir
            .clone()
            .filter(|d| d.is_dir())
            .or_else(|| self.vault.as_ref().map(|v| PathBuf::from(&v.root_path)))
            .or_else(|| {
                directories::UserDirs::new().and_then(|u| u.document_dir().map(Path::to_path_buf))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        let suggested = suggested_pdf_filename(&relative_path);

        #[cfg(windows)]
        let receiver = win_save_dialog::prompt_pdf_save_path(initial_dir, suggested);
        #[cfg(not(windows))]
        let receiver = cx.prompt_for_new_path(&initial_dir, Some(&suggested));

        cx.spawn(async move |this, cx| {
            let pick_result: Result<Option<PathBuf>, String> = match receiver.await {
                Ok(Ok(path)) => Ok(path),
                Ok(Err(err)) => Err(err.to_string()),
                Err(_) => Ok(None),
            };

            let _ = this.update(cx, |view, cx| {
                let is_same_dialog = matches!(
                    view.active_overlay.as_ref(),
                    Some(ActiveOverlay::ExportPdf(d))
                        if !d.exporting
                            && d.vault_id == target_vault_id
                            && d.relative_path.eq_ignore_ascii_case(&relative_path)
                );
                if !is_same_dialog {
                    return;
                }
                if let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut() {
                    d.picking_path = false;
                }

                let raw_chosen = match pick_result {
                    Ok(Some(path)) => path,
                    Ok(None) => {
                        cx.notify();
                        return;
                    }
                    Err(err) => {
                        if let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut() {
                            d.error = Some(err);
                        }
                        cx.notify();
                        return;
                    }
                };

                let normalized = ensure_pdf_extension(raw_chosen);
                if let Some(dir) = normalized.parent().map(Path::to_path_buf) {
                    view.pdf_last_export_dir = Some(dir);
                }
                if normalized.is_dir() {
                    if let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut() {
                        d.error = Some("目标路径是一个文件夹，请重新选择文件名".to_string());
                    }
                    cx.notify();
                    return;
                }
                if path_exists(&normalized) {
                    let keep_both_path = next_available_pdf_path(&normalized);
                    if let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut() {
                        d.pending_conflict = Some(PdfExportConflict {
                            target_path: normalized,
                            keep_both_path,
                        });
                        d.error = None;
                        d.completed = None;
                    }
                    cx.notify();
                    return;
                }

                view.start_pdf_export_to_path(normalized, false, cx);
            });
        })
        .detach();
    }

    /// Confirms overwriting the existing destination PDF and begins exporting.
    pub(crate) fn overwrite_pending_pdf_conflict(&mut self, cx: &mut Context<Self>) {
        let conflict = match self.active_overlay.as_mut() {
            Some(ActiveOverlay::ExportPdf(d)) if !d.exporting => d.pending_conflict.take(),
            _ => None,
        };
        if let Some(conflict) = conflict {
            self.start_pdf_export_to_path(conflict.target_path, true, cx);
        }
    }

    /// Keeps both the existing file and the new export by saving to a numbered sibling filename.
    pub(crate) fn keep_both_pending_pdf_conflict(&mut self, cx: &mut Context<Self>) {
        let conflict = match self.active_overlay.as_mut() {
            Some(ActiveOverlay::ExportPdf(d)) if !d.exporting => d.pending_conflict.take(),
            _ => None,
        };
        if let Some(conflict) = conflict {
            let dest = if path_exists(&conflict.keep_both_path) {
                next_available_pdf_path(&conflict.target_path)
            } else {
                conflict.keep_both_path
            };
            self.start_pdf_export_to_path(dest, false, cx);
        }
    }

    /// Dismisses the file-conflict confirmation popup without modifying any files.
    pub(crate) fn cancel_pending_pdf_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveOverlay::ExportPdf(d)) = self.active_overlay.as_mut()
            && d.pending_conflict.take().is_some()
        {
            cx.notify();
        }
    }

    /// Snapshots target state cheaply on the UI thread and executes Markdown parsing, image
    /// fetching/decoding, PDF rendering, and atomic file commit off the UI thread.
    fn start_pdf_export_to_path(
        &mut self,
        output_path: PathBuf,
        allow_overwrite: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveOverlay::ExportPdf(dialog)) = self.active_overlay.as_mut() else {
            return;
        };
        if dialog.exporting {
            return;
        }
        let vault_id = dialog.vault_id;
        let relative_path = dialog.relative_path.clone();
        let tab_id = dialog.tab_id;
        let mermaid_mode = dialog.mermaid_mode;

        self.pdf_export_seq = self.pdf_export_seq.wrapping_add(1).max(1);
        let job_id = self.pdf_export_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_active_pdf_export();
        self.pdf_export_cancel = Some(Arc::clone(&cancel));

        if let Some(ActiveOverlay::ExportPdf(dialog)) = self.active_overlay.as_mut() {
            dialog.active_job_id = Some(job_id);
            dialog.picking_path = false;
            dialog.pending_conflict = None;
            dialog.exporting = true;
            dialog.error = None;
            dialog.completed = None;
        }
        cx.notify();

        // Capture live Markdown text safely: verify exact (vault_id, relative_path) identity for
        // BOTH the active session and any stashed inactive tab session before trusting the buffer.
        let markdown_source: Option<String> = if self.session.as_ref().is_some_and(|s| {
            s.vault_id == vault_id && s.relative_path.eq_ignore_ascii_case(&relative_path)
        }) {
            Some(self.editor.current_text(cx))
        } else if let Some(tid) = tab_id
            && let Some(tab) = self.tabs.tabs().iter().find(|t| t.id == tid)
            && let Some(stashed) = tab.session.as_ref()
            && stashed.vault_id == vault_id
            && stashed.relative_path.eq_ignore_ascii_case(&relative_path)
        {
            self.editor.text_for_source(stashed.source_id, cx)
        } else {
            None
        };

        let theme = self.build_pdf_markdown_theme(self.pdf_export_prefs.theme_choice, cx);
        let prefs = self.pdf_export_prefs.clone();
        let auto_remote = self.user_config.preview_load_remote_images;
        // O(1) Arc handle snapshot of preview image cache (no Markdown parse or byte copy on UI thread).
        let cached_images = self.image_cache.snapshot_loaded_images();

        let client = self.service_client.clone();
        let remote_fetcher = self.remote_images.clone();

        let job = ExportJobInput {
            job_id,
            cancel,
            vault_id,
            relative_path,
            markdown_source,
            theme,
            prefs,
            mermaid_mode,
            auto_remote,
            cached_images,
            output_path,
            allow_overwrite,
        };

        cx.spawn(async move |this, cx| {
            let mut job = job;
            if job.cancel.load(Ordering::Acquire) {
                return;
            }

            // 1. Resolve Markdown source via daemon if the target note wasn't loaded in memory.
            let source_text = match job.markdown_source.take() {
                Some(text) => text,
                None => match client
                    .open_document(job.vault_id, job.relative_path.clone())
                    .await
                {
                    Ok(doc) => doc.content,
                    Err(err) => {
                        if job.cancel.load(Ordering::Acquire) {
                            return;
                        }
                        let _ = this.update(cx, |view, cx| {
                            if let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut()
                                && d.active_job_id == Some(job.job_id)
                            {
                                d.exporting = false;
                                d.active_job_id = None;
                                d.error = Some(format!("读取笔记内容失败：{}", err.message));
                                view.pdf_export_cancel = None;
                            }
                            cx.notify();
                        });
                        return;
                    }
                },
            };

            if job.cancel.load(Ordering::Acquire) {
                return;
            }

            // 2. Parse Markdown off the UI thread and extract local/remote image targets once.
            let (parsed, local_targets, remote_targets) = cx
                .background_executor()
                .spawn(async move {
                    let parsed = MarkdownDocument::parse(&source_text);
                    let local_targets = parsed.collect_local_image_targets();
                    let remote_targets = parsed.collect_remote_image_targets();
                    (parsed, local_targets, remote_targets)
                })
                .await;

            if job.cancel.load(Ordering::Acquire) {
                return;
            }

            // 3. Gather raw local and opt-in/cached remote image bytes asynchronously.
            let mut collected: HashMap<String, CollectedImage> = HashMap::new();
            let mut fetched_count = 0usize;

            for target in local_targets {
                if job.cancel.load(Ordering::Acquire) {
                    return;
                }
                if collected.contains_key(&target) || fetched_count >= MAX_EXPORT_IMAGES {
                    continue;
                }
                let cache_key = ImageKey::local(job.vault_id, &job.relative_path, &target);
                if let Some(cached) = job.cached_images.get(&cache_key)
                    && let Some(fmt) = gpui_format_to_local(cached.format())
                {
                    collected.insert(
                        target.clone(),
                        CollectedImage::Encoded {
                            format: fmt,
                            payload: RawImagePayload::Cached(Arc::clone(cached)),
                            fallback_title: target,
                        },
                    );
                    fetched_count += 1;
                    continue;
                }
                if !is_image_path(&target) {
                    continue;
                }
                fetched_count += 1;
                match client
                    .read_local_image(job.vault_id, job.relative_path.clone(), target.clone())
                    .await
                {
                    Ok(asset) => {
                        collected.insert(
                            target.clone(),
                            CollectedImage::Encoded {
                                format: asset.format,
                                payload: RawImagePayload::Owned(asset.bytes),
                                fallback_title: target,
                            },
                        );
                    }
                    Err(err) => {
                        collected.insert(
                            target.clone(),
                            CollectedImage::Notice {
                                title: target,
                                subtitle: format!("本地图片加载失败：{}", err.message),
                            },
                        );
                    }
                }
            }

            for url in remote_targets {
                if job.cancel.load(Ordering::Acquire) {
                    return;
                }
                if collected.contains_key(&url) || fetched_count >= MAX_EXPORT_IMAGES {
                    continue;
                }
                let cache_key = ImageKey::Remote(url.clone());
                if let Some(cached) = job.cached_images.get(&cache_key)
                    && let Some(fmt) = gpui_format_to_local(cached.format())
                {
                    collected.insert(
                        url.clone(),
                        CollectedImage::Encoded {
                            format: fmt,
                            payload: RawImagePayload::Cached(Arc::clone(cached)),
                            fallback_title: url,
                        },
                    );
                    fetched_count += 1;
                    continue;
                }
                if job.auto_remote {
                    fetched_count += 1;
                    if let Err(err) = validate_remote_url(&url) {
                        collected.insert(
                            url.clone(),
                            CollectedImage::Notice {
                                title: url,
                                subtitle: format!("远程图片已拦截：{}", err.message()),
                            },
                        );
                        continue;
                    }
                    match remote_fetcher.fetch(&url) {
                        Ok(rx) => match rx.await {
                            Ok(Ok(img)) => {
                                collected.insert(
                                    url.clone(),
                                    CollectedImage::Encoded {
                                        format: img.format,
                                        payload: RawImagePayload::Owned(img.bytes),
                                        fallback_title: url,
                                    },
                                );
                            }
                            Ok(Err(err)) => {
                                collected.insert(
                                    url.clone(),
                                    CollectedImage::Notice {
                                        title: url,
                                        subtitle: format!("远程图片加载失败：{}", err.message()),
                                    },
                                );
                            }
                            Err(_) => {
                                collected.insert(
                                    url.clone(),
                                    CollectedImage::Notice {
                                        title: url,
                                        subtitle: "远程图片加载请求被中断".to_string(),
                                    },
                                );
                            }
                        },
                        Err(err) => {
                            collected.insert(
                                url.clone(),
                                CollectedImage::Notice {
                                    title: url,
                                    subtitle: format!("远程图片加载失败：{}", err.message()),
                                },
                            );
                        }
                    }
                }
            }

            if job.cancel.load(Ordering::Acquire) {
                return;
            }

            // 4. Decode all images (including SVG rasterization & >16MP downsampling), load
            //    system fonts, run TeX/Mermaid/Markdown PDF layout, and atomically commit on a
            //    background thread so the UI thread never blocks.
            let display_title = if job.prefs.include_title {
                compute_display_title(&job.relative_path, &parsed)
            } else {
                None
            };
            let meta_title = display_title
                .clone()
                .unwrap_or_else(|| note_file_stem(&job.relative_path).to_string());

            let out_path = job.output_path.clone();
            let chosen_for_ui = job.output_path;
            let theme_for_bg = job.theme;
            let cancel_for_bg = Arc::clone(&job.cancel);
            let allow_overwrite = job.allow_overwrite;
            let prefs = job.prefs;
            let mermaid_mode = job.mermaid_mode;

            let export_result = cx
                .background_executor()
                .spawn(async move {
                    if cancel_for_bg.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    let mut pdf_images: HashMap<String, PdfImageAsset> =
                        HashMap::with_capacity(collected.len());
                    for (key, item) in collected {
                        if cancel_for_bg.load(Ordering::Acquire) {
                            return Ok(None);
                        }
                        let asset = match item {
                            CollectedImage::Encoded {
                                format,
                                payload,
                                fallback_title,
                            } => decode_payload_to_pdf_asset(format, payload, &fallback_title),
                            CollectedImage::Notice { title, subtitle } => {
                                PdfImageAsset::Notice { title, subtitle }
                            }
                        };
                        pdf_images.insert(key, asset);
                    }

                    let options = PdfExportOptions {
                        page_size: prefs.page_size,
                        orientation: prefs.orientation,
                        margins: prefs.margins,
                        scale: (prefs.scale_percent as f32 / 100.0).clamp(0.75, 1.35),
                        document_title: display_title,
                        show_frontmatter: prefs.show_frontmatter,
                        show_page_numbers: prefs.show_page_numbers,
                        include_outlines: prefs.include_outlines,
                        mermaid_mode,
                        mermaid_block_modes: HashMap::new(),
                        metadata: DocumentMetadata {
                            title: meta_title,
                            author: String::new(),
                            subject: String::new(),
                            creator: "Weftleaf · 笺织".to_string(),
                        },
                        images: pdf_images,
                    };

                    let font_book = shared_system_font_book()?;
                    write_pdf_atomically(&out_path, allow_overwrite, &cancel_for_bg, |writer| {
                        export_markdown_to_pdf(&parsed, &theme_for_bg, &options, &font_book, writer)
                    })
                })
                .await;

            if job.cancel.load(Ordering::Acquire) {
                return;
            }

            let job_id = job.job_id;
            let _ = this.update(cx, |view, cx| {
                if job.cancel.load(Ordering::Acquire) {
                    return;
                }
                let is_active_job = matches!(
                    view.active_overlay.as_ref(),
                    Some(ActiveOverlay::ExportPdf(d)) if d.active_job_id == Some(job_id)
                );
                if is_active_job {
                    view.pdf_export_cancel = None;
                }
                match export_result {
                    Ok(Some(summary)) => {
                        let file_display = chosen_for_ui
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("PDF");
                        view.info_notice = Some(format!(
                            "已导出 PDF（{} 页）：{file_display}",
                            summary.page_count
                        ));
                        if is_active_job
                            && let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut()
                        {
                            d.exporting = false;
                            d.active_job_id = None;
                            d.error = None;
                            d.completed = Some(PdfExportCompleted {
                                output_path: chosen_for_ui,
                                summary,
                            });
                        }
                    }
                    Ok(None) => {
                        // Cancelled cleanly before commit.
                        if is_active_job
                            && let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut()
                        {
                            d.exporting = false;
                            d.active_job_id = None;
                        }
                    }
                    Err(msg) => {
                        if is_active_job
                            && let Some(ActiveOverlay::ExportPdf(d)) = view.active_overlay.as_mut()
                        {
                            d.exporting = false;
                            d.active_job_id = None;
                            d.error = Some(msg);
                        } else if !is_active_job {
                            view.info_notice = Some(msg);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Renders the centered PDF export configuration & status modal card.
    pub(crate) fn render_export_pdf_card(
        &self,
        state: &PdfExportDialogState,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefs = &self.pdf_export_prefs;
        let is_continuous = prefs.page_size == PdfPageSize::Continuous;

        let mut card = div()
            .id("export-pdf-modal-card")
            .w(px(540.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation());

        // Header
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .min_w_0()
                        .child(
                            div()
                                .size(px(34.0))
                                .rounded(radius::MD)
                                .bg(p.accent_soft)
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(
                                    sized_icon(WeftleafIcon::FileDown, 18.0).text_color(p.accent),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(ui_rem(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child("导出为 PDF"),
                                )
                                .child(
                                    div()
                                        .text_size(ui_rem(11.5))
                                        .text_color(p.text_secondary)
                                        .truncate()
                                        .child(state.relative_path.clone()),
                                ),
                        ),
                )
                .child(
                    Button::new("export-pdf-close-x")
                        .ghost()
                        .compact()
                        .icon(sized_icon(WeftleafIcon::Close, 14.0))
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_active_overlay(window, cx);
                        })),
                ),
        );

        // Option rows container
        let mut opts_box = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(radius::LG)
            .bg(p.canvas)
            .border_1()
            .border_color(p.border_subtle);

        // 1. Page size
        opts_box = opts_box.child(option_row(
            "纸张尺寸",
            p,
            PdfPageSize::ALL
                .iter()
                .enumerate()
                .map(|(i, &size)| {
                    let active = prefs.page_size == size;
                    choice_pill(
                        ("pdf-size", i),
                        size.label(),
                        active,
                        state.exporting,
                        p,
                        cx.listener(move |view, _, _, cx| {
                            view.pdf_export_prefs.page_size = size;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        ));

        // 2. Orientation (fixed paper sizes only)
        if !is_continuous {
            opts_box = opts_box.child(option_row(
                "页面方向",
                p,
                [PdfOrientation::Portrait, PdfOrientation::Landscape]
                    .into_iter()
                    .enumerate()
                    .map(|(i, orient)| {
                        let active = prefs.orientation == orient;
                        choice_pill(
                            ("pdf-orient", i),
                            orient.label(),
                            active,
                            state.exporting,
                            p,
                            cx.listener(move |view, _, _, cx| {
                                view.pdf_export_prefs.orientation = orient;
                                cx.notify();
                            }),
                        )
                    })
                    .collect(),
            ));
        }

        // 3. Margins
        opts_box = opts_box.child(option_row(
            "页面边距",
            p,
            PdfMargins::ALL
                .iter()
                .enumerate()
                .map(|(i, &margin)| {
                    let active = prefs.margins == margin;
                    choice_pill(
                        ("pdf-margin", i),
                        margin.label(),
                        active,
                        state.exporting,
                        p,
                        cx.listener(move |view, _, _, cx| {
                            view.pdf_export_prefs.margins = margin;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        ));

        // 4. Theme choice
        opts_box = opts_box.child(option_row(
            "视觉主题",
            p,
            PdfThemeChoice::ALL
                .iter()
                .enumerate()
                .map(|(i, &choice)| {
                    let active = prefs.theme_choice == choice;
                    choice_pill(
                        ("pdf-theme", i),
                        choice.label(),
                        active,
                        state.exporting,
                        p,
                        cx.listener(move |view, _, _, cx| {
                            view.pdf_export_prefs.theme_choice = choice;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        ));

        // 5. Scale presets
        opts_box = opts_box.child(option_row(
            "内容缩放",
            p,
            [85u16, 95, 100, 110, 120]
                .into_iter()
                .enumerate()
                .map(|(i, pct)| {
                    let active = prefs.scale_percent == pct;
                    let label = format!("{pct}%");
                    choice_pill(
                        ("pdf-scale", i),
                        label,
                        active,
                        state.exporting,
                        p,
                        cx.listener(move |view, _, _, cx| {
                            view.pdf_export_prefs.scale_percent = pct;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        ));

        // 6. Toggle chips
        let mut toggles = vec![
            toggle_chip(
                "pdf-opt-title",
                "笔记大标题",
                prefs.include_title,
                state.exporting,
                p,
                cx.listener(|view, _, _, cx| {
                    view.pdf_export_prefs.include_title = !view.pdf_export_prefs.include_title;
                    cx.notify();
                }),
            ),
            toggle_chip(
                "pdf-opt-fm",
                "笔记属性",
                prefs.show_frontmatter,
                state.exporting,
                p,
                cx.listener(|view, _, _, cx| {
                    view.pdf_export_prefs.show_frontmatter =
                        !view.pdf_export_prefs.show_frontmatter;
                    cx.notify();
                }),
            ),
            toggle_chip(
                "pdf-opt-outlines",
                "PDF 目录书签",
                prefs.include_outlines,
                state.exporting,
                p,
                cx.listener(|view, _, _, cx| {
                    view.pdf_export_prefs.include_outlines =
                        !view.pdf_export_prefs.include_outlines;
                    cx.notify();
                }),
            ),
            toggle_chip(
                "pdf-opt-lineno",
                "代码块行号",
                prefs.show_code_line_numbers,
                state.exporting,
                p,
                cx.listener(|view, _, _, cx| {
                    view.pdf_export_prefs.show_code_line_numbers =
                        !view.pdf_export_prefs.show_code_line_numbers;
                    cx.notify();
                }),
            ),
        ];
        if !is_continuous {
            toggles.push(toggle_chip(
                "pdf-opt-pageno",
                "页脚页码",
                prefs.show_page_numbers,
                state.exporting,
                p,
                cx.listener(|view, _, _, cx| {
                    view.pdf_export_prefs.show_page_numbers =
                        !view.pdf_export_prefs.show_page_numbers;
                    cx.notify();
                }),
            ));
        }
        opts_box = opts_box.child(option_row("包含内容", p, toggles));

        card = card.child(opts_box);

        // Error notice
        if let Some(ref err) = state.error {
            card = card.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .bg(p.status_err_bg)
                    .border_1()
                    .border_color(p.status_err_border)
                    .text_size(ui_rem(12.0))
                    .text_color(p.status_err)
                    .child(err.clone()),
            );
        }

        // Completion banner with direct Open / Reveal actions
        if let Some(ref done) = state.completed {
            let open_path = done.output_path.clone();
            let reveal_path = done.output_path.clone();
            let file_name = done
                .output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("export.pdf");
            let detail = format!(
                "已导出 {file_name}（{} 页 · {} 书签 · {} 链接 · {} 图片）",
                done.summary.page_count,
                done.summary.outline_count,
                done.summary.link_count,
                done.summary.image_count
            );

            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(radius::MD)
                    .bg(p.accent_soft)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(detail),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("export-pdf-open-file")
                                    .primary()
                                    .compact()
                                    .label("打开 PDF")
                                    .on_click(move |_, _, cx| {
                                        cx.open_with_system(&open_path);
                                    }),
                            )
                            .child(
                                Button::new("export-pdf-reveal-file")
                                    .ghost()
                                    .compact()
                                    .label("在文件夹中显示")
                                    .on_click(move |_, _, cx| {
                                        cx.reveal_path(&reveal_path);
                                    }),
                            ),
                    ),
            );
        }

        // Footer buttons
        let primary_label = if state.exporting {
            "正在导出 PDF…"
        } else if state.picking_path {
            "正在选择保存位置…"
        } else if state.completed.is_some() {
            "重新导出..."
        } else {
            "选择位置并导出..."
        };

        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(ui_rem(11.5))
                        .text_color(p.text_secondary)
                        .child("矢量文字、公式与 Mermaid 图表均与预览样式一致"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::new("export-pdf-cancel")
                                .ghost()
                                .compact()
                                .label(if state.exporting {
                                    "取消导出"
                                } else if state.completed.is_some() {
                                    "完成"
                                } else {
                                    "取消"
                                })
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.close_active_overlay(window, cx);
                                })),
                        )
                        .child(
                            Button::new("export-pdf-confirm")
                                .primary()
                                .compact()
                                .disabled(state.exporting || state.picking_path)
                                .label(primary_label)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.trigger_pdf_export_save(window, cx);
                                })),
                        ),
                ),
        );

        card.into_any_element()
    }

    /// Renders the modal confirmation dialog when the chosen PDF destination already exists,
    /// allowing the user to Overwrite, Keep Both, or Cancel.
    pub(crate) fn render_export_pdf_conflict_modal(
        &self,
        conflict: &PdfExportConflict,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target_name = conflict
            .target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("export.pdf")
            .to_string();
        let keep_both_name = conflict
            .keep_both_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("export (1).pdf")
            .to_string();
        let full_path = conflict.target_path.display().to_string();

        div()
            .id("export-pdf-conflict-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.30))
            .flex()
            .items_center()
            .justify_center()
            .px(px(20.0))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _, _, cx| {
                cx.stop_propagation();
                view.cancel_pending_pdf_conflict(cx);
            }))
            .child(
                div()
                    .id("export-pdf-conflict-card")
                    .w(px(460.0))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .p(px(20.0))
                    .rounded(radius::XL)
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_subtle)
                    .shadow(elevation::floating(&p))
                    .occlude()
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .size(px(34.0))
                                    .rounded(radius::MD)
                                    .bg(p.status_warn_bg)
                                    .border_1()
                                    .border_color(p.status_warn_border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(
                                        sized_icon(WeftleafIcon::TriangleAlert, 17.0)
                                            .text_color(p.status_warn),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(ui_rem(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child("目标位置已存在同名文件"),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_rem(11.5))
                                            .text_color(p.text_secondary)
                                            .truncate()
                                            .child(target_name.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(radius::MD)
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border_subtle)
                            .child(
                                div()
                                    .text_size(ui_rem(12.5))
                                    .text_color(p.text_primary)
                                    .child(format!(
                                        "文件「{target_name}」已存在。你可以覆盖原文件，或选择“两者都保留”另存为「{keep_both_name}」。"
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(format!("路径：{full_path}")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                Button::new("export-pdf-conflict-cancel")
                                    .ghost()
                                    .compact()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.cancel_pending_pdf_conflict(cx);
                                    })),
                            )
                            .child(
                                Button::new("export-pdf-conflict-keep-both")
                                    .outline()
                                    .compact()
                                    .label("两者都保留")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.keep_both_pending_pdf_conflict(cx);
                                    })),
                            )
                            .child(
                                Button::new("export-pdf-conflict-overwrite")
                                    .primary()
                                    .compact()
                                    .label("覆盖")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.overwrite_pending_pdf_conflict(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn option_row(label: &'static str, p: WeftleafPalette, controls: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(12.0))
        .child(
            div()
                .w(px(74.0))
                .flex_shrink_0()
                .pt(px(4.0))
                .text_size(ui_rem(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .flex_1()
                .min_w_0()
                .gap(px(6.0))
                .children(controls),
        )
        .into_any_element()
}

fn choice_pill(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<gpui_kit::SharedString>,
    active: bool,
    disabled: bool,
    p: WeftleafPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> AnyElement {
    let bg = if active { p.accent_soft } else { p.surface };
    let border = if active { p.accent } else { p.border_subtle };
    let fg = if active { p.accent } else { p.text_primary };
    let mut el = div()
        .id(id)
        .px(px(10.0))
        .py(px(4.0))
        .rounded(radius::SM)
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(ui_rem(12.0))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(fg)
        .child(label.into());
    if !disabled {
        el = el.cursor_pointer().on_click(on_click);
    }
    el.into_any_element()
}

fn toggle_chip(
    id: impl Into<gpui_kit::ElementId>,
    label: &'static str,
    checked: bool,
    disabled: bool,
    p: WeftleafPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> AnyElement {
    let bg = if checked { p.accent_soft } else { p.surface };
    let border = if checked { p.accent } else { p.border_subtle };
    let fg = if checked { p.accent } else { p.text_secondary };
    let mut el = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(9.0))
        .py(px(4.0))
        .rounded(radius::SM)
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(ui_rem(12.0))
        .text_color(fg)
        .when(checked, |d| {
            d.child(sized_icon(WeftleafIcon::Check, 12.0).text_color(p.accent))
        })
        .child(label);
    if !disabled {
        el = el.cursor_pointer().on_click(on_click);
    }
    el.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggested_pdf_filename_strips_markdown_ext_and_sanitizes_windows_chars() {
        assert_eq!(suggested_pdf_filename("notes/架构设计.md"), "架构设计.pdf");
        assert_eq!(suggested_pdf_filename("demo.markdown"), "demo.pdf");
        assert_eq!(suggested_pdf_filename("a/b:c*d?.md"), "b_c_d_.pdf");
    }

    #[test]
    fn ensure_pdf_extension_appends_when_missing_and_preserves_existing() {
        assert_eq!(
            ensure_pdf_extension(PathBuf::from("C:/tmp/report")),
            PathBuf::from("C:/tmp/report.pdf")
        );
        assert_eq!(
            ensure_pdf_extension(PathBuf::from("C:/tmp/report.PDF")),
            PathBuf::from("C:/tmp/report.PDF")
        );
    }

    #[test]
    fn next_available_pdf_path_increments_cleanly_for_keep_both() {
        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("架构设计.pdf");
        fs::write(&existing, b"existing").expect("seed existing");
        assert!(path_exists(&existing));

        // First collision -> `架构设计 (1).pdf`
        let first = next_available_pdf_path(&existing);
        assert_eq!(first, dir.path().join("架构设计 (1).pdf"));

        // Second collision -> `架构设计 (2).pdf`
        fs::write(&first, b"copy-1").expect("seed copy 1");
        let second = next_available_pdf_path(&existing);
        assert_eq!(second, dir.path().join("架构设计 (2).pdf"));

        // Picking an already-numbered file `架构设计 (1).pdf` increments to `(2)` rather than `(1) (1)`.
        assert_eq!(
            next_available_pdf_path(&first),
            dir.path().join("架构设计 (2).pdf")
        );

        // Preserves uppercase `.PDF` extension when present.
        let upper = dir.path().join("Report.PDF");
        fs::write(&upper, b"upper").expect("seed upper");
        assert_eq!(
            next_available_pdf_path(&upper),
            dir.path().join("Report (1).PDF")
        );
    }

    #[test]
    fn write_pdf_atomically_respects_no_overwrite_and_cancellation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("protected.pdf");
        fs::write(&target, b"original-pdf-data").expect("seed target");

        let cancel = AtomicBool::new(false);
        let err = write_pdf_atomically(&target, false, &cancel, |w| {
            std::io::Write::write_all(w, b"%PDF-1.7\n").expect("write");
            Ok(PdfExportSummary {
                page_count: 1,
                outline_count: 0,
                link_count: 0,
                image_count: 0,
            })
        })
        .expect_err("must reject unconfirmed overwrite");
        assert!(err.contains("已存在"), "unexpected error: {err}");
        assert_eq!(fs::read(&target).expect("read"), b"original-pdf-data");

        // Cancellation before commit must not overwrite the existing file.
        let cancelled = AtomicBool::new(false);
        let res = write_pdf_atomically(&target, true, &cancelled, |w| {
            std::io::Write::write_all(w, b"%PDF-1.7\n").expect("write");
            cancelled.store(true, Ordering::Release);
            Ok(PdfExportSummary {
                page_count: 1,
                outline_count: 0,
                link_count: 0,
                image_count: 0,
            })
        })
        .expect("cancelled write returns Ok(None)");
        assert!(res.is_none());
        assert_eq!(fs::read(&target).expect("read"), b"original-pdf-data");
    }

    #[test]
    fn downsample_dimensions_keeps_under_16mp_and_scales_above() {
        assert_eq!(downsample_dimensions_if_needed(4000, 4000), None);
        let (w, h) = downsample_dimensions_if_needed(8000, 6000).expect("must downsample 48MP");
        assert!(u64::from(w) * u64::from(h) <= MAX_PDF_IMAGE_PIXELS);
        let ratio = (w as f64 / h as f64) - (8000.0 / 6000.0);
        assert!(ratio.abs() < 0.02, "aspect ratio drifted: {w}x{h}");
    }

    #[test]
    fn decode_svg_and_gif_produce_straight_rgba_assets() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="rgb(20,120,220)" fill-opacity="0.5"/></svg>"#;
        match decode_bytes_to_pdf_asset(LocalImageFormat::Svg, svg.to_vec(), "demo.svg") {
            PdfImageAsset::Rgba {
                pixels,
                width,
                height,
            } => {
                assert_eq!((width, height), (80, 40));
                assert_eq!(pixels.len(), (width * height * 4) as usize);
                // Verify straight (un-premultiplied) RGB channels at center pixel.
                let idx = ((20 * width + 40) * 4) as usize;
                assert!(pixels[idx + 3] >= 120 && pixels[idx + 3] <= 135);
                assert!(
                    pixels[idx + 2] >= 210,
                    "expected un-premultiplied blue ~220, got {}",
                    pixels[idx + 2]
                );
            }
            other => panic!("expected Rgba for SVG, got {other:?}"),
        }

        // Encode a tiny 4x4 GIF in memory and verify GIF decoding succeeds.
        let mut gif_buf = Vec::new();
        let mut img = image::RgbaImage::new(4, 4);
        for p in img.pixels_mut() {
            *p = image::Rgba([30, 160, 90, 255]);
        }
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut gif_buf),
                image::ImageFormat::Gif,
            )
            .expect("encode gif");
        match decode_bytes_to_pdf_asset(LocalImageFormat::Gif, gif_buf, "anim.gif") {
            PdfImageAsset::Rgba { width, height, .. } => assert_eq!((width, height), (4, 4)),
            other => panic!("expected Rgba for GIF, got {other:?}"),
        }
    }
}
