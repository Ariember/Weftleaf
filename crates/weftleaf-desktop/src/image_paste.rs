//! Clipboard image paste support for Weftleaf's source editor and inline preview editor.
//!
//! Intercepts `Ctrl+V` / `Cmd+V` (and context-menu Paste) via GPUI Kit's `on_paste` hook when the
//! clipboard carries an image bitmap (`ClipboardEntry::Image`) or copied image file(s)
//! (`ClipboardEntry::ExternalPaths`) without meaningful plain text. Heavy work (BMP→PNG transcoding
//! for Windows `CF_DIB` screenshots, file reading, and daemon IPC persistence) runs off the UI
//! thread; stale completions after switching documents never mutate the newly active buffer.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use gpui_kit::component::input::TextareaState;
use gpui_kit::{
    ClipboardEntry, ClipboardItem, Context, Entity, Focusable as _, ImageFormat, Window,
};
use weftleaf_core::{
    CoreError, ErrorCode, LocalImageFormat, MAX_PREVIEW_IMAGE_BYTES, SaveLocalImageRequest,
    SavedLocalImage, detect_image_format_strict, extension_lower, format_file_size,
    inspect_image_dimensions, is_image_path, validate_image_dimensions,
};

use crate::preview::ImageKey;
use crate::views::WeftleafApp;

/// Maximum number of image files pasted in a single multi-file clipboard operation.
const MAX_PASTED_IMAGES_PER_OP: usize = 10;
/// Maximum concurrent async image paste tasks to keep background queues bounded.
const MAX_CONCURRENT_IMAGE_PASTES: usize = 4;
/// Upper bound for raw uncompressed clipboard BMP (`CF_DIB`) before transcoding to PNG (64 MiB).
const MAX_CLIPBOARD_BMP_BYTES: usize = 64 * 1024 * 1024;

/// Where a completed image paste should insert its generated Markdown link(s).
#[derive(Clone)]
pub(crate) enum PasteInsertTarget {
    MainEditor,
    InlineBlock(Entity<TextareaState>),
}

/// Raw clipboard image payload extracted synchronously inside `on_paste`.
#[derive(Debug, Clone)]
pub(crate) enum ClipboardImagePayload {
    Memory {
        bytes: Vec<u8>,
        format: ImageFormat,
    },
    Files {
        paths: Vec<PathBuf>,
        /// Optional in-memory bitmap fallback (e.g. apps that place both a transient file path and DIB).
        fallback: Option<(Vec<u8>, ImageFormat)>,
    },
}

/// Validated, IPC-ready image payload produced on a background thread.
#[derive(Debug, Clone)]
pub(crate) struct PreparedPasteImage {
    pub bytes: Vec<u8>,
    pub format: LocalImageFormat,
    pub suggested_name: Option<String>,
    pub alt_text: String,
}

/// Returns `true` when clipboard text contains actual text rather than whitespace or rich-text
/// object-replacement placeholders (`U+FFFC`) emitted when copying a single image from Word/editors.
pub(crate) fn has_meaningful_clipboard_text(text: &str) -> bool {
    text.chars()
        .any(|ch| !ch.is_whitespace() && ch != '\u{FFFC}')
}

/// Extracts an image paste payload from `clipboard` when no meaningful plain text is present.
///
/// Returning `None` lets GPUI Kit's default text paste run untouched (for example, copying cells
/// from Excel/Word puts both `CF_UNICODETEXT` and a bitmap snapshot on the Windows clipboard).
pub(crate) fn extract_clipboard_image_payload(
    clipboard: &ClipboardItem,
) -> Option<ClipboardImagePayload> {
    let has_text = clipboard.entries().iter().any(|entry| {
        matches!(entry, ClipboardEntry::String(s) if has_meaningful_clipboard_text(&s.text))
    });
    if has_text {
        return None;
    }

    let mut image_paths = Vec::new();
    let mut memory_image: Option<(Vec<u8>, ImageFormat)> = None;

    for entry in clipboard.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(ext) => {
                for path in &ext.0 {
                    if image_paths.len() >= MAX_PASTED_IMAGES_PER_OP {
                        break;
                    }
                    let path_str = path.to_string_lossy();
                    if is_image_path(&path_str) {
                        image_paths.push(path.clone());
                    }
                }
            }
            ClipboardEntry::Image(img) if memory_image.is_none() && !img.bytes.is_empty() => {
                memory_image = Some((img.bytes.clone(), img.format));
            }
            _ => {}
        }
    }

    if !image_paths.is_empty() {
        Some(ClipboardImagePayload::Files {
            paths: image_paths,
            fallback: memory_image,
        })
    } else {
        memory_image.map(|(bytes, format)| ClipboardImagePayload::Memory { bytes, format })
    }
}

fn map_gpui_image_format(format: ImageFormat) -> Option<LocalImageFormat> {
    match format {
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

/// Converts uncompressed BMP bytes (such as Windows `CF_DIB` screenshots) into compact PNG bytes.
pub(crate) fn transcode_bmp_to_png(bmp_bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bmp_bytes.is_empty() {
        return Err("剪贴板位图数据为空".to_string());
    }
    if bmp_bytes.len() > MAX_CLIPBOARD_BMP_BYTES {
        return Err(format!(
            "剪贴板位图体积（{}）超过安全解码上限（{}）",
            format_file_size(bmp_bytes.len() as u64),
            format_file_size(MAX_CLIPBOARD_BMP_BYTES as u64),
        ));
    }
    let dims = inspect_image_dimensions(LocalImageFormat::Bmp, bmp_bytes);
    validate_image_dimensions(dims)?;

    let decoded = image::load_from_memory_with_format(bmp_bytes, image::ImageFormat::Bmp)
        .map_err(|err| format!("无法解码剪贴板位图：{err}"))?;
    let mut png_bytes = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .map_err(|err| format!("无法将剪贴板位图编码为 PNG：{err}"))?;

    if png_bytes.len() as u64 > MAX_PREVIEW_IMAGE_BYTES {
        return Err(format!(
            "转换后的 PNG 图片体积（{}）超过 {} 上限",
            format_file_size(png_bytes.len() as u64),
            format_file_size(MAX_PREVIEW_IMAGE_BYTES),
        ));
    }
    Ok(png_bytes)
}

fn prepare_memory_image(bytes: Vec<u8>, format: ImageFormat) -> Result<PreparedPasteImage, String> {
    if bytes.is_empty() {
        return Err("剪贴板图片内容为空".to_string());
    }
    if format == ImageFormat::Bmp {
        let png_bytes = transcode_bmp_to_png(&bytes)?;
        return Ok(PreparedPasteImage {
            bytes: png_bytes,
            format: LocalImageFormat::Png,
            suggested_name: None,
            alt_text: String::new(),
        });
    }

    if bytes.len() as u64 > MAX_PREVIEW_IMAGE_BYTES {
        return Err(format!(
            "剪贴板图片体积（{}）超过 {} 上限",
            format_file_size(bytes.len() as u64),
            format_file_size(MAX_PREVIEW_IMAGE_BYTES),
        ));
    }
    let hinted = map_gpui_image_format(format);
    let allow_svg = hinted == Some(LocalImageFormat::Svg);
    let detected = detect_image_format_strict(&bytes, allow_svg)
        .ok_or_else(|| "剪贴板图片格式不受支持或数据不完整".to_string())?;
    let dims = inspect_image_dimensions(detected, &bytes);
    validate_image_dimensions(dims)?;

    Ok(PreparedPasteImage {
        bytes,
        format: detected,
        suggested_name: None,
        alt_text: String::new(),
    })
}

fn prepare_image_file(path: &Path) -> Result<PreparedPasteImage, String> {
    let display_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("无法读取粘贴的图片文件 `{display_name}`：{err}"))?;
    if !meta.is_file() {
        return Err(format!("`{display_name}` 不是普通文件"));
    }
    if meta.len() == 0 {
        return Err(format!("图片文件 `{display_name}` 为空"));
    }
    if meta.len() > MAX_PREVIEW_IMAGE_BYTES {
        return Err(format!(
            "图片文件 `{display_name}`（{}）超过 {} 上限",
            format_file_size(meta.len()),
            format_file_size(MAX_PREVIEW_IMAGE_BYTES),
        ));
    }

    let bytes =
        std::fs::read(path).map_err(|err| format!("读取图片文件 `{display_name}` 失败：{err}"))?;
    let allow_svg = extension_lower(&display_name).as_deref() == Some("svg");
    let detected = detect_image_format_strict(&bytes, allow_svg)
        .ok_or_else(|| format!("`{display_name}` 不是有效的受支持图片格式"))?;
    let dims = inspect_image_dimensions(detected, &bytes);
    validate_image_dimensions(dims)?;

    let alt_text = path
        .file_stem()
        .map(|s| s.to_string_lossy().trim().to_string())
        .unwrap_or_default();

    Ok(PreparedPasteImage {
        bytes,
        format: detected,
        suggested_name: Some(display_name),
        alt_text,
    })
}

/// Runs on a background thread to read copied image files and/or transcode clipboard BMP to PNG.
pub(crate) fn prepare_clipboard_payload(
    payload: ClipboardImagePayload,
) -> Result<Vec<PreparedPasteImage>, String> {
    match payload {
        ClipboardImagePayload::Memory { bytes, format } => {
            Ok(vec![prepare_memory_image(bytes, format)?])
        }
        ClipboardImagePayload::Files { paths, fallback } => {
            let mut prepared = Vec::with_capacity(paths.len());
            let mut first_error: Option<String> = None;

            for path in paths {
                match prepare_image_file(&path) {
                    Ok(item) => prepared.push(item),
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }

            if !prepared.is_empty() {
                Ok(prepared)
            } else if let Some((bytes, format)) = fallback {
                Ok(vec![prepare_memory_image(bytes, format)?])
            } else {
                Err(first_error.unwrap_or_else(|| "未能读取剪贴板中的图片文件".to_string()))
            }
        }
    }
}

/// Formats a Markdown inline image link using a clean relative path (`assets/...`).
pub(crate) fn format_markdown_image(alt: &str, relative_path: &str) -> String {
    let escaped_alt = alt
        .trim()
        .replace(['\r', '\n'], " ")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let needs_angle_brackets = relative_path
        .chars()
        .any(|c| c.is_whitespace() || c == '(' || c == ')');
    if needs_angle_brackets {
        format!("![{escaped_alt}](<{relative_path}>)")
    } else {
        format!("![{escaped_alt}]({relative_path})")
    }
}

struct PersistedPasteEntry {
    saved: SavedLocalImage,
    bytes: Vec<u8>,
    alt_text: String,
}

impl WeftleafApp {
    /// Intercepts paste actions inside editable Markdown editors when the clipboard holds an image.
    ///
    /// Returns `true` when the paste is claimed as an image paste (preventing default text paste);
    /// returns `false` so normal text paste runs unchanged.
    pub(crate) fn handle_editor_paste(
        &mut self,
        clipboard: &ClipboardItem,
        target: PasteInsertTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.graph_open || self.file_preview.is_some() {
            return false;
        }
        // Ensure the actual document editor (and not a nested Ctrl+F search box) holds focus.
        let target_focused = match &target {
            PasteInsertTarget::MainEditor => self.editor.is_focused(window, cx),
            PasteInsertTarget::InlineBlock(input) => {
                input.read(cx).focus_handle(cx).is_focused(window)
            }
        };
        if !target_focused {
            return false;
        }

        let Some(session) = self.session.as_ref() else {
            return false;
        };
        if session.is_readonly() {
            return false;
        }

        let Some(payload) = extract_clipboard_image_payload(clipboard) else {
            return false;
        };

        if self.active_image_pastes >= MAX_CONCURRENT_IMAGE_PASTES {
            self.info_notice = Some("已有图片正在保存，请稍候再粘贴".to_string());
            cx.notify();
            return true;
        }

        let vault_id = session.vault_id;
        let source_id = session.source_id;
        let from_relative_path = session.relative_path.clone();
        let client = self.service_client.clone();

        self.active_image_pastes = self.active_image_pastes.saturating_add(1);
        self.banner_error = None;
        self.info_notice = Some("正在保存粘贴的图片…".to_string());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let prepared_res = cx
                .background_executor()
                .spawn(async move { prepare_clipboard_payload(payload) })
                .await;

            let (entries, error) = match prepared_res {
                Ok(items) => {
                    let mut saved_entries = Vec::with_capacity(items.len());
                    let mut first_err: Option<CoreError> = None;
                    for item in items {
                        let req = SaveLocalImageRequest {
                            vault_id,
                            from_relative_path: from_relative_path.clone(),
                            suggested_name: item.suggested_name,
                            format_hint: Some(item.format),
                            bytes: item.bytes.clone(),
                        };
                        match client.save_local_image(req).await {
                            Ok(saved) => saved_entries.push(PersistedPasteEntry {
                                saved,
                                bytes: item.bytes,
                                alt_text: item.alt_text,
                            }),
                            Err(err) => {
                                if err.code == ErrorCode::TransportDisconnected {
                                    first_err = Some(err);
                                    break;
                                }
                                first_err.get_or_insert(err);
                            }
                        }
                    }
                    (saved_entries, first_err)
                }
                Err(reason) => (
                    Vec::new(),
                    Some(CoreError::new(ErrorCode::UnsupportedEncoding, reason)),
                ),
            };

            let _ = this.update_in(cx, |view, window, cx| {
                view.active_image_pastes = view.active_image_pastes.saturating_sub(1);
                if !entries.is_empty()
                    || error
                        .as_ref()
                        .is_some_and(|e| e.code == ErrorCode::TransportDisconnected)
                {
                    let parent = crate::view_models::parent_dir(&from_relative_path);
                    let assets = if parent.is_empty() {
                        "assets".to_owned()
                    } else {
                        format!("{parent}/assets")
                    };
                    view.refresh_browsed_directory(vault_id, parent, window, cx);
                    view.refresh_browsed_directory(vault_id, &assets, window, cx);
                }
                view.banner_error = error;
                if entries.is_empty() {
                    view.info_notice = None;
                } else {
                    let mut markdown_parts = Vec::with_capacity(entries.len());
                    let mut saved_paths = Vec::with_capacity(entries.len());

                    for entry in entries {
                        let rel_md = entry.saved.markdown_relative_path.clone();
                        let dims = inspect_image_dimensions(entry.saved.format, &entry.bytes);
                        let key = ImageKey::local(vault_id, &from_relative_path, &rel_md);
                        view.image_cache.insert_loaded(
                            key,
                            entry.saved.format,
                            entry.bytes,
                            Some(entry.saved.vault_relative_path.clone()),
                            dims,
                        );
                        markdown_parts.push(format_markdown_image(&entry.alt_text, &rel_md));
                        saved_paths.push(rel_md);
                    }

                    let same_vault = view.vault.as_ref().map(|v| v.vault_id) == Some(vault_id);
                    let same_editable_doc = view
                        .session
                        .as_ref()
                        .is_some_and(|s| s.source_id == source_id && !s.is_readonly());

                    let markdown_snippet = markdown_parts.join("\n\n");
                    let inserted = if same_vault && same_editable_doc {
                        match &target {
                            PasteInsertTarget::MainEditor => {
                                view.editor.replace_selection(&markdown_snippet, window, cx);
                                true
                            }
                            PasteInsertTarget::InlineBlock(input) => {
                                let still_active = view
                                    .inline_edit
                                    .as_ref()
                                    .is_some_and(|e| e.source_id == source_id && e.input == *input);
                                if still_active {
                                    input.update(cx, |state, cx| {
                                        state.replace(markdown_snippet, window, cx);
                                    });
                                    true
                                } else {
                                    false
                                }
                            }
                        }
                    } else {
                        false
                    };

                    let summary = if saved_paths.len() == 1 {
                        saved_paths[0].clone()
                    } else {
                        format!("{} 张图片（{} 等）", saved_paths.len(), saved_paths[0])
                    };
                    view.info_notice = Some(if inserted {
                        format!("已粘贴图片至 {summary}")
                    } else {
                        format!("图片已保存至 {summary}（目标编辑区已切换，未自动插入链接）")
                    });
                }
                cx.notify();
            });
        })
        .detach();

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{ClipboardString, ExternalPaths, Image};

    fn minimal_png_bytes() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([0x33, 0x66, 0x99, 0xFF]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn minimal_bmp_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(3, 2, image::Rgb([0xAA, 0xBB, 0xCC]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Bmp)
            .unwrap();
        out
    }

    #[test]
    fn text_paste_takes_precedence_over_coexisting_bitmap() {
        let mut item = ClipboardItem::new_string("hello world".to_string());
        item.entries.push(ClipboardEntry::Image(Image::from_bytes(
            ImageFormat::Png,
            minimal_png_bytes(),
        )));
        assert!(extract_clipboard_image_payload(&item).is_none());
    }

    #[test]
    fn object_replacement_placeholder_text_does_not_block_image_paste() {
        let mut item = ClipboardItem {
            entries: vec![ClipboardEntry::String(ClipboardString::new(
                " \u{FFFC}\r\n".to_string(),
            ))],
        };
        item.entries.push(ClipboardEntry::Image(Image::from_bytes(
            ImageFormat::Png,
            minimal_png_bytes(),
        )));
        assert!(matches!(
            extract_clipboard_image_payload(&item),
            Some(ClipboardImagePayload::Memory {
                format: ImageFormat::Png,
                ..
            })
        ));
    }

    #[test]
    fn external_paths_filters_image_files_and_ignores_non_images() {
        let non_images = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec![PathBuf::from("README.md"), PathBuf::from("notes.txt")].into(),
            ))],
        };
        assert!(extract_clipboard_image_payload(&non_images).is_none());

        let mixed = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec![
                    PathBuf::from("README.md"),
                    PathBuf::from("C:/tmp/架构图.png"),
                    PathBuf::from("C:/tmp/photo.jpg"),
                ]
                .into(),
            ))],
        };
        match extract_clipboard_image_payload(&mixed) {
            Some(ClipboardImagePayload::Files { paths, .. }) => {
                assert_eq!(paths.len(), 2);
                assert!(paths[0].ends_with("架构图.png"));
                assert!(paths[1].ends_with("photo.jpg"));
            }
            other => panic!("expected Files payload, got {other:?}"),
        }
    }

    #[test]
    fn bmp_clipboard_screenshot_transcodes_to_valid_png() {
        let bmp = minimal_bmp_bytes();
        let prepared = prepare_clipboard_payload(ClipboardImagePayload::Memory {
            bytes: bmp,
            format: ImageFormat::Bmp,
        })
        .unwrap();
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].format, LocalImageFormat::Png);
        assert!(prepared[0].bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(prepared[0].suggested_name.is_none());
        let dims = inspect_image_dimensions(LocalImageFormat::Png, &prepared[0].bytes).unwrap();
        assert_eq!((dims.width, dims.height), (3, 2));
    }

    #[test]
    fn prepare_files_falls_back_to_memory_bitmap_when_path_is_missing() {
        let payload = ClipboardImagePayload::Files {
            paths: vec![PathBuf::from("Z:/definitely-missing-file-weftleaf.png")],
            fallback: Some((minimal_png_bytes(), ImageFormat::Png)),
        };
        let prepared = prepare_clipboard_payload(payload).unwrap();
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].format, LocalImageFormat::Png);
    }

    #[test]
    fn format_markdown_image_escapes_alt_brackets_and_keeps_clean_relative_path() {
        assert_eq!(
            format_markdown_image("", "assets/paste-20261204-144501.png"),
            "![](assets/paste-20261204-144501.png)"
        );
        assert_eq!(
            format_markdown_image("架构 [v2]\n图", "assets/架构-v2.png"),
            "![架构 \\[v2\\] 图](assets/架构-v2.png)"
        );
        assert_eq!(
            format_markdown_image("pic", "assets/with space.png"),
            "![pic](<assets/with space.png>)"
        );
    }
}
