//! Native GPUI read-only image viewer and common file preview renderer.
//!
//! Zero WebView: renders local images (PNG/JPEG/GIF/WebP/BMP/SVG/ICO/TIFF) with zoom & backdrop controls,
//! CSV/TSV tables, JSON/TOML/YAML/code/plain-text with line numbers and light semantic tinting,
//! ZIP archive listings, and clean metadata cards with safe OS shell actions for binary documents.

use std::path::Path;
use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, FontWeight, Hsla, ImageSource, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, div, img, px, relative, rgb,
};
use weftleaf_core::{
    ArchiveEntrySummary, FilePreviewCategory, FilePreviewContent, ImageDimensions,
    LocalImageFormat, TablePreviewData, format_file_size,
};

use crate::theme::WeftleafPalette;
use crate::view_models::{FilePreviewSession, ImageBackdrop, ImageZoomMode, PreviewSubMode};
use crate::views::WeftleafApp;

/// Returns a distinct Lucide icon and subtle accent color for non-Markdown files in the sidebar & header.
pub(crate) fn category_icon(
    category: FilePreviewCategory,
    p: WeftleafPalette,
) -> (AssetIconName, Hsla) {
    match category {
        FilePreviewCategory::Image | FilePreviewCategory::Svg => {
            (AssetIconName::FileImage, p.accent)
        }
        FilePreviewCategory::Table => (AssetIconName::FileSpreadsheet, p.status_ok),
        FilePreviewCategory::Json | FilePreviewCategory::Toml | FilePreviewCategory::Yaml => {
            (AssetIconName::FileBraces, p.status_warn)
        }
        FilePreviewCategory::Code | FilePreviewCategory::Markup => {
            (AssetIconName::FileCode, p.text_secondary)
        }
        FilePreviewCategory::Archive => (AssetIconName::FileArchive, p.status_warn),
        FilePreviewCategory::Audio => (AssetIconName::FileMusic, p.accent),
        FilePreviewCategory::Video => (AssetIconName::FileVideoCamera, p.accent),
        FilePreviewCategory::Database => (AssetIconName::Database, p.text_secondary),
        FilePreviewCategory::Pdf | FilePreviewCategory::Office => {
            (AssetIconName::FileText, p.text_secondary)
        }
        FilePreviewCategory::PlainText
        | FilePreviewCategory::Executable
        | FilePreviewCategory::Binary => (AssetIconName::File, p.text_secondary),
    }
}

impl WeftleafApp {
    pub(crate) fn render_file_preview_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette;
        let Some(fp) = &self.file_preview else {
            return div().into_any_element();
        };
        let preview = &fp.preview;
        let (cat_icon, cat_color) = category_icon(preview.category, p);
        let filename = preview
            .relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&preview.relative_path)
            .to_string();
        let dir_prefix = preview
            .relative_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.replace('/', " / "));
        let rel_for_refresh = preview.relative_path.clone();
        let canonical_for_reveal = preview.canonical_path.clone();
        let canonical_for_open = preview.canonical_path.clone();
        let allow_system_open = preview.allow_system_open;

        let format_badge = match &preview.content {
            FilePreviewContent::Image { format, .. } => format.label().to_string(),
            FilePreviewContent::Text { language_label, .. } => language_label.clone(),
            FilePreviewContent::Archive { format_label, .. } => format_label.clone(),
            FilePreviewContent::Unsupported { format_label, .. } => format_label.clone(),
        };

        let mut header_actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(4.0));

        // Contextual controls per preview kind
        match &preview.content {
            FilePreviewContent::Image {
                format,
                svg_source,
                dimensions,
                ..
            } => {
                let is_svg = *format == LocalImageFormat::Svg && svg_source.is_some();
                let show_image_controls = !is_svg || fp.sub_mode == PreviewSubMode::Visual;

                if is_svg {
                    header_actions = header_actions.child(render_submode_switcher(
                        "fp-svg-vis",
                        "图像",
                        "fp-svg-raw",
                        "源码",
                        fp.sub_mode,
                        p,
                        cx,
                    ));
                }

                if show_image_controls {
                    let has_dims = dimensions.is_some();
                    let zoom_label = fp.image_zoom.label();
                    let backdrop_tip =
                        format!("背景底色：{}（点击切换）", fp.image_backdrop.label());
                    header_actions = header_actions
                        .child(
                            Button::new("fp-zoom-out")
                                .ghost()
                                .small()
                                .icon(Icon::new(AssetIconName::ZoomOut))
                                .tooltip("缩小")
                                .disabled(!has_dims)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(fp) = view.file_preview.as_mut() {
                                        fp.image_zoom = fp.image_zoom.zoom_out();
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("fp-zoom-reset")
                                .ghost()
                                .small()
                                .label(zoom_label)
                                .tooltip("在「适应窗口」与「100% 原始尺寸」之间切换")
                                .disabled(!has_dims)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(fp) = view.file_preview.as_mut() {
                                        fp.image_zoom = fp.image_zoom.toggle_fit_actual();
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("fp-zoom-in")
                                .ghost()
                                .small()
                                .icon(Icon::new(AssetIconName::ZoomIn))
                                .tooltip("放大")
                                .disabled(!has_dims)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(fp) = view.file_preview.as_mut() {
                                        fp.image_zoom = fp.image_zoom.zoom_in();
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("fp-backdrop")
                                .ghost()
                                .small()
                                .icon(IconName::Palette)
                                .tooltip(backdrop_tip)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(fp) = view.file_preview.as_mut() {
                                        fp.image_backdrop = fp.image_backdrop.cycle();
                                        cx.notify();
                                    }
                                })),
                        );
                } else if let Some(src) = svg_source {
                    let copy_text = src.clone();
                    header_actions = header_actions.child(
                        Button::new("fp-copy-svg")
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .tooltip("复制 SVG 源码")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                view.info_notice = Some("已复制 SVG 源码到剪贴板".to_string());
                                cx.notify();
                            })),
                    );
                }
            }
            FilePreviewContent::Text {
                text,
                formatted_text,
                table,
                can_open_in_editor,
                ..
            } => {
                if table.is_some() {
                    header_actions = header_actions.child(render_submode_switcher(
                        "fp-tbl-vis",
                        "表格",
                        "fp-tbl-raw",
                        "原文",
                        fp.sub_mode,
                        p,
                        cx,
                    ));
                } else if formatted_text.is_some() {
                    header_actions = header_actions.child(render_submode_switcher(
                        "fp-json-vis",
                        "格式化",
                        "fp-json-raw",
                        "原文",
                        fp.sub_mode,
                        p,
                        cx,
                    ));
                }

                let copy_payload = if fp.sub_mode == PreviewSubMode::Visual
                    && let Some(fmt_text) = formatted_text
                {
                    fmt_text.clone()
                } else {
                    text.clone()
                };
                header_actions = header_actions.child(
                    Button::new("fp-copy-text")
                        .ghost()
                        .small()
                        .icon(IconName::Copy)
                        .tooltip("复制预览内容")
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_payload.clone()));
                            view.info_notice = Some("已复制预览文本到剪贴板".to_string());
                            cx.notify();
                        })),
                );

                if *can_open_in_editor {
                    let edit_path = preview.relative_path.clone();
                    header_actions = header_actions.child(
                        Button::new("fp-edit-as-text")
                            .outline()
                            .small()
                            .label("文本编辑")
                            .tooltip("在源码编辑器中以 UTF-8 打开并编辑此文件")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.open_document_now(edit_path.clone(), None, false, window, cx);
                            })),
                    );
                }
            }
            FilePreviewContent::Archive { .. } | FilePreviewContent::Unsupported { .. } => {}
        }

        // Common actions: Refresh, Reveal in Explorer, Open with System App
        header_actions = header_actions
            .child(div().w(px(1.0)).h(px(16.0)).mx(px(4.0)).bg(p.border))
            .child(
                Button::new("fp-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .tooltip("重新载入预览")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_file_preview_now(rel_for_refresh.clone(), false, window, cx);
                    })),
            )
            .child(
                Button::new("fp-reveal-explorer")
                    .ghost()
                    .small()
                    .icon(Icon::new(AssetIconName::FolderSearch))
                    .tooltip("在文件资源管理器中显示")
                    .on_click(move |_, _, cx| {
                        cx.reveal_path(Path::new(&canonical_for_reveal));
                    }),
            )
            .when(allow_system_open, |el| {
                el.child(
                    Button::new("fp-open-system")
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .tooltip("用系统默认应用打开")
                        .on_click(move |_, _, cx| {
                            cx.open_with_system(Path::new(&canonical_for_open));
                        }),
                )
            });

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .min_w_0()
                    .child(Icon::new(cat_icon).small().text_color(cat_color))
                    .when_some(dir_prefix, |el, dir| {
                        el.child(
                            div()
                                .text_size(px(12.5))
                                .text_color(p.text_secondary)
                                .child(format!("{dir} /")),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(filename),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(p.accent_soft)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.accent)
                            .child(format_badge),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(p.hover_bg)
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child("只读预览"),
                    ),
            )
            .child(header_actions);

        let body: AnyElement = match &preview.content {
            FilePreviewContent::Image {
                format,
                dimensions,
                svg_source,
                svg_truncated,
                ..
            } => {
                if *format == LocalImageFormat::Svg
                    && fp.sub_mode == PreviewSubMode::Raw
                    && let Some(src) = svg_source
                {
                    let total_lines = src.lines().count().max(1);
                    render_code_preview_body(
                        src,
                        "SVG",
                        "UTF-8",
                        total_lines,
                        total_lines,
                        *svg_truncated,
                        Some("SVG 矢量图源码（只读）"),
                        None,
                        p,
                    )
                } else {
                    render_image_viewer_body(fp, *format, *dimensions, p)
                }
            }
            FilePreviewContent::Text {
                language_label,
                text,
                encoding_label,
                line_count,
                total_lines,
                truncated,
                formatted_text,
                structured_summary,
                parse_warning,
                table,
                ..
            } => {
                if let Some(tbl) = table
                    && fp.sub_mode == PreviewSubMode::Visual
                {
                    render_table_preview_body(
                        tbl,
                        structured_summary.as_deref(),
                        encoding_label,
                        *truncated,
                        p,
                    )
                } else {
                    let display_text = if fp.sub_mode == PreviewSubMode::Visual
                        && let Some(fmt_text) = formatted_text
                    {
                        fmt_text.as_str()
                    } else {
                        text.as_str()
                    };
                    render_code_preview_body(
                        display_text,
                        language_label,
                        encoding_label,
                        *line_count,
                        *total_lines,
                        *truncated,
                        structured_summary.as_deref(),
                        parse_warning.as_deref(),
                        p,
                    )
                }
            }
            FilePreviewContent::Archive {
                format_label,
                entries,
                total_entries,
                truncated,
                note,
            } => render_archive_preview_body(
                format_label,
                entries,
                *total_entries,
                *truncated,
                note.as_deref(),
                preview.size_bytes,
                p,
            ),
            FilePreviewContent::Unsupported {
                format_label,
                reason,
                detail,
                dimensions,
            } => render_unsupported_overview_card(
                fp,
                format_label,
                reason,
                detail.as_deref(),
                *dimensions,
                p,
            ),
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .h_full()
            .gap(px(10.0))
            .child(header)
            .child(body)
            .into_any_element()
    }
}

fn render_submode_switcher(
    vis_id: &'static str,
    vis_label: &'static str,
    raw_id: &'static str,
    raw_label: &'static str,
    current: PreviewSubMode,
    p: WeftleafPalette,
    cx: &mut Context<WeftleafApp>,
) -> impl IntoElement {
    let tab = |id: &'static str, label: &'static str, mode: PreviewSubMode| {
        let selected = current == mode;
        div()
            .id(id)
            .px(px(9.0))
            .py(px(2.0))
            .rounded(px(5.0))
            .text_size(px(12.0))
            .cursor_pointer()
            .when(selected, |el| {
                el.bg(p.panel_bg)
                    .text_color(p.text_primary)
                    .font_weight(FontWeight::MEDIUM)
                    .shadow_xs()
            })
            .when(!selected, |el| {
                el.text_color(p.text_secondary)
                    .hover(move |s| s.text_color(p.text_primary))
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(fp) = view.file_preview.as_mut() {
                    fp.sub_mode = mode;
                    cx.notify();
                }
            }))
            .child(label)
    };

    div()
        .flex()
        .flex_row()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(px(7.0))
        .bg(p.hover_bg)
        .mr(px(4.0))
        .child(tab(vis_id, vis_label, PreviewSubMode::Visual))
        .child(tab(raw_id, raw_label, PreviewSubMode::Raw))
}

fn render_image_viewer_body(
    fp: &FilePreviewSession,
    format: LocalImageFormat,
    dimensions: Option<ImageDimensions>,
    p: WeftleafPalette,
) -> AnyElement {
    let stage_bg: Hsla = match fp.image_backdrop {
        ImageBackdrop::Neutral => p.sidebar_bg,
        ImageBackdrop::Light => rgb(0xFFFFFF).into(),
        ImageBackdrop::Dark => rgb(0x111418).into(),
    };

    let Some(gpui_img) = &fp.gpui_image else {
        return div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(p.text_secondary)
            .child("无法构建图像缓冲")
            .into_any_element();
    };

    let img_id = gpui_img.id();
    let fallback_bg = p.status_warn_bg;
    let fallback_border = p.status_warn;
    let fallback_fg = p.text_primary;
    let fallback_sub = p.text_secondary;

    let image_el: AnyElement = match (fp.image_zoom, dimensions) {
        (ImageZoomMode::Scale(scale), Some(dims)) => {
            let scaled_w = ((dims.width as f32) * scale).max(16.0);
            let scaled_h = ((dims.height as f32) * scale).max(16.0);
            img(ImageSource::Image(Arc::clone(gpui_img)))
                .id(("file-preview-img", img_id))
                .w(px(scaled_w))
                .h(px(scaled_h))
                .flex_none()
                .object_fit(ObjectFit::Contain)
                .rounded(px(4.0))
                .with_fallback(move || {
                    render_decode_fallback(fallback_bg, fallback_border, fallback_fg, fallback_sub)
                })
                .into_any_element()
        }
        _ => img(ImageSource::Image(Arc::clone(gpui_img)))
            .id(("file-preview-img", img_id))
            .max_w_full()
            .max_h_full()
            .object_fit(ObjectFit::ScaleDown)
            .rounded(px(4.0))
            .with_fallback(move || {
                render_decode_fallback(fallback_bg, fallback_border, fallback_fg, fallback_sub)
            })
            .into_any_element(),
    };

    let stage = if fp.image_zoom.is_fit() || dimensions.is_none() {
        div()
            .id("fp-image-stage-fit")
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .p(px(20.0))
            .rounded(px(8.0))
            .bg(stage_bg)
            .border_1()
            .border_color(p.border)
            .child(image_el)
    } else {
        div()
            .id("fp-image-stage-scroll")
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_scroll()
            .p(px(20.0))
            .rounded(px(8.0))
            .bg(stage_bg)
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w_full()
                    .min_h_full()
                    .child(image_el),
            )
    };

    let dim_text = dimensions
        .map(|d| format!("{} × {} px", d.width, d.height))
        .unwrap_or_else(|| "尺寸未知".to_string());
    let mut meta_parts = vec![
        format!("格式：{}", format.label()),
        dim_text,
        format!("体积：{}", format_file_size(fp.preview.size_bytes)),
        format!("缩放：{}", fp.image_zoom.label()),
        format!("底色：{}", fp.image_backdrop.label()),
    ];
    if let Some(ts) = fp.preview.modified_unix_ms {
        meta_parts.push(format!("修改于 {}", format_unix_ms_utc8_or_utc(ts)));
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(px(8.0))
        .child(stage)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(4.0))
                .text_size(px(11.5))
                .text_color(p.text_secondary)
                .child(meta_parts.join("  ·  "))
                .when_some(fp.preview.revision.as_ref(), |el, rev| {
                    let short = &rev.as_str()[..rev.as_str().len().min(19)];
                    el.child(format!("摘要 {short}"))
                }),
        )
        .into_any_element()
}

fn render_decode_fallback(bg: Hsla, border: Hsla, fg: Hsla, sub: Hsla) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.0))
        .px(px(18.0))
        .py(px(14.0))
        .rounded(px(8.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child("图片解码失败"),
        )
        .child(
            div().text_size(px(12.0)).text_color(sub).child(
                "文件可能已损坏或使用了当前渲染器暂不支持的子编码，请尝试用系统默认应用打开",
            ),
        )
        .into_any_element()
}

fn render_table_preview_body(
    table: &TablePreviewData,
    summary: Option<&str>,
    encoding_label: &str,
    truncated: bool,
    p: WeftleafPalette,
) -> AnyElement {
    let col_count = table.column_count.max(1);
    let mut header_row = div()
        .flex()
        .flex_row()
        .bg(p.sidebar_bg)
        .border_b_1()
        .border_color(p.border)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(12.0))
        .text_color(p.text_primary)
        .child(
            div()
                .flex_none()
                .w(px(46.0))
                .px(px(8.0))
                .py(px(6.0))
                .border_r_1()
                .border_color(p.border)
                .text_color(p.text_secondary)
                .child("#"),
        );

    for col in 0..col_count {
        let label = table
            .headers
            .get(col)
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("列 {}", col + 1));
        header_row = header_row.child(
            div()
                .flex_none()
                .w(px(170.0))
                .px(px(10.0))
                .py(px(6.0))
                .when(col + 1 < col_count, |d| {
                    d.border_r_1().border_color(p.border)
                })
                .truncate()
                .child(label),
        );
    }

    let mut rows_box = div().flex().flex_col();
    for (r_idx, row) in table.rows.iter().enumerate() {
        let mut r_el = div()
            .flex()
            .flex_row()
            .border_b_1()
            .border_color(p.border)
            .text_size(px(12.5))
            .text_color(p.text_primary)
            .when(r_idx % 2 == 1, |d| d.bg(p.sidebar_bg))
            .child(
                div()
                    .flex_none()
                    .w(px(46.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .border_r_1()
                    .border_color(p.border)
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .child(format!("{}", r_idx + 1)),
            );

        for col in 0..col_count {
            let cell = row.get(col).cloned().unwrap_or_default();
            r_el = r_el.child(
                div()
                    .flex_none()
                    .w(px(170.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .when(col + 1 < col_count, |d| {
                        d.border_r_1().border_color(p.border)
                    })
                    .truncate()
                    .child(cell),
            );
        }
        rows_box = rows_box.child(r_el);
    }

    let summary_text = summary
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{} 列 × {} 行", table.column_count, table.total_rows));

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(summary_text)
                .child(format!("编码：{encoding_label}")),
        )
        .when(truncated || table.truncated, |el| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(p.status_warn_bg)
                    .text_size(px(11.5))
                    .text_color(p.status_warn)
                    .child(format!(
                        "表格行数或列数较多，为保持界面流畅仅展示前 {} 行（总计 {} 行）",
                        table.rows.len(),
                        table.total_rows
                    )),
            )
        })
        .child(
            div()
                .id("fp-table-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_scroll()
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border)
                .bg(p.panel_bg)
                .child(div().flex().flex_col().child(header_row).child(rows_box)),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_code_preview_body(
    text: &str,
    language_label: &str,
    encoding_label: &str,
    line_count: usize,
    total_lines: usize,
    truncated: bool,
    structured_summary: Option<&str>,
    parse_warning: Option<&str>,
    p: WeftleafPalette,
) -> AnyElement {
    let mut lines_col = div()
        .id("fp-code-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_scroll()
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(p.sidebar_bg)
        .border_1()
        .border_color(p.border)
        .text_size(px(13.0))
        .line_height(relative(1.55));

    let is_diff = language_label.eq_ignore_ascii_case("diff");
    let is_kv = matches!(
        language_label,
        "JSON" | "TOML" | "YAML" | "INI / 配置" | "ENV"
    );

    for (idx, line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        let (line_bg, line_color) = classify_preview_line_style(line, is_diff, is_kv, p);

        let mut row = div()
            .flex()
            .flex_row()
            .items_start()
            .min_w_full()
            .px(px(10.0))
            .when_some(line_bg, |d, bg| d.bg(bg))
            .child(
                div()
                    .flex_none()
                    .w(px(44.0))
                    .pr(px(10.0))
                    .text_right()
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .child(format!("{line_no}")),
            );

        if is_kv && let Some((key_part, sep, val_part)) = split_kv_preview_line(line) {
            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .min_w_0()
                    .child(div().flex_none().text_color(p.accent).child(key_part))
                    .child(div().flex_none().text_color(p.text_secondary).child(sep))
                    .child(div().text_color(p.text_primary).child(val_part)),
            );
        } else {
            row = row.child(
                div()
                    .min_w_0()
                    .text_color(line_color)
                    .child(if line.is_empty() {
                        " ".to_string()
                    } else {
                        line.to_string()
                    }),
            );
        }

        lines_col = lines_col.child(row);
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(px(8.0))
        .when_some(structured_summary, |el, summary| {
            el.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.sidebar_bg)
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(summary.to_string())
                    .child(format!("{language_label} · {encoding_label}")),
            )
        })
        .when_some(parse_warning, |el, warn| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.status_warn_bg)
                    .border_1()
                    .border_color(p.status_warn)
                    .text_size(px(12.0))
                    .text_color(p.status_warn)
                    .child(warn.to_string()),
            )
        })
        .when(truncated, |el| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(p.status_warn_bg)
                    .text_size(px(11.5))
                    .text_color(p.status_warn)
                    .child(format!(
                        "文件内容较长，当前只读预览仅展示前 {line_count} 行（扫描到 {total_lines} 行）；完整查看可使用系统默认应用打开"
                    )),
            )
        })
        .child(lines_col)
        .into_any_element()
}

fn classify_preview_line_style(
    line: &str,
    is_diff: bool,
    is_kv: bool,
    p: WeftleafPalette,
) -> (Option<Hsla>, Hsla) {
    if is_diff {
        if line.starts_with('+') && !line.starts_with("+++") {
            return (Some(p.accent_soft), p.status_ok);
        }
        if line.starts_with('-') && !line.starts_with("---") {
            return (Some(p.status_err_bg), p.status_err);
        }
        if line.starts_with("@@") {
            return (Some(p.hover_bg), p.accent);
        }
    }
    let trimmed = line.trim_start();
    if trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with("/*")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("-- ")
        || (is_kv && trimmed.starts_with(';'))
    {
        return (None, p.text_secondary);
    }
    if is_kv && trimmed.starts_with('[') && trimmed.ends_with(']') {
        return (None, p.accent);
    }
    (None, p.text_primary)
}

fn split_kv_preview_line(line: &str) -> Option<(String, String, String)> {
    let trimmed = line.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with(';')
        || trimmed.starts_with('[')
    {
        return None;
    }
    // JSON `"key": value`
    if trimmed.starts_with('"')
        && let Some(colon) = line.find("\":")
    {
        let key_end = colon + 1;
        return Some((
            line[..key_end].to_string(),
            ":".to_string(),
            line[key_end + 1..].to_string(),
        ));
    }
    // TOML / INI / ENV `key = value`
    if let Some(eq) = line.find('=') {
        let left = &line[..eq];
        let left_trim = left.trim();
        if !left_trim.is_empty()
            && left_trim
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '"'))
        {
            return Some((
                left.to_string(),
                "=".to_string(),
                line[eq + 1..].to_string(),
            ));
        }
    }
    // YAML `key: value`
    if let Some(colon) = line.find(':') {
        let left = &line[..colon];
        let left_trim = left.trim();
        if !left_trim.is_empty()
            && !left_trim.starts_with('-')
            && !left_trim.contains(' ')
            && line[colon + 1..].starts_with([' ', '\t'])
        {
            return Some((
                left.to_string(),
                ":".to_string(),
                line[colon + 1..].to_string(),
            ));
        }
    }
    None
}

fn render_archive_preview_body(
    format_label: &str,
    entries: &[ArchiveEntrySummary],
    total_entries: usize,
    truncated: bool,
    note: Option<&str>,
    archive_size_bytes: u64,
    p: WeftleafPalette,
) -> AnyElement {
    let mut list = div()
        .id("fp-archive-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
        .rounded(px(8.0))
        .border_1()
        .border_color(p.border)
        .bg(p.panel_bg);

    if entries.is_empty() {
        list = list.child(
            div()
                .p(px(16.0))
                .text_size(px(12.5))
                .text_color(p.text_secondary)
                .child("压缩归档中没有可列出的条目"),
        );
    } else {
        for (idx, entry) in entries.iter().enumerate() {
            let icon = if entry.is_dir {
                IconName::Folder
            } else {
                IconName::File
            };
            let icon_color = if entry.is_dir {
                p.accent
            } else {
                p.text_secondary
            };
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(p.border)
                    .when(idx % 2 == 1, |d| d.bg(p.sidebar_bg))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(Icon::new(icon).small().text_color(icon_color))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(p.text_primary)
                                    .child(entry.path.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child(if entry.is_dir {
                                "目录".to_string()
                            } else {
                                format_file_size(entry.uncompressed_bytes)
                            }),
                    ),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(p.sidebar_bg)
                .border_1()
                .border_color(p.border)
                .text_size(px(12.0))
                .text_color(p.text_secondary)
                .child(format!("{format_label} · 共 {total_entries} 个条目"))
                .child(format!(
                    "归档体积：{}",
                    format_file_size(archive_size_bytes)
                )),
        )
        .when(truncated, |el| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(p.status_warn_bg)
                    .text_size(px(11.5))
                    .text_color(p.status_warn)
                    .child(format!(
                        "条目较多，当前仅展示前 {} 项（总计 {total_entries} 项）",
                        entries.len()
                    )),
            )
        })
        .when_some(note, |el, n| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(p.accent_soft)
                    .text_size(px(11.5))
                    .text_color(p.accent)
                    .child(n.to_string()),
            )
        })
        .child(list)
        .into_any_element()
}

fn render_unsupported_overview_card(
    fp: &FilePreviewSession,
    format_label: &str,
    reason: &str,
    detail: Option<&str>,
    dimensions: Option<ImageDimensions>,
    p: WeftleafPalette,
) -> AnyElement {
    let preview = &fp.preview;
    let (cat_icon, cat_color) = category_icon(preview.category, p);
    let filename = preview
        .relative_path
        .rsplit('/')
        .next()
        .unwrap_or(&preview.relative_path)
        .to_string();
    let canonical_open = preview.canonical_path.clone();
    let canonical_reveal = preview.canonical_path.clone();

    let mut meta_rows: Vec<(&'static str, String)> = vec![
        ("相对路径", preview.relative_path.clone()),
        ("文件大小", format_file_size(preview.size_bytes)),
        ("类型提示", preview.mime_hint.clone()),
    ];
    if let Some(d) = dimensions {
        meta_rows.push(("图片尺寸", format!("{} × {} px", d.width, d.height)));
    }
    if let Some(det) = detail {
        meta_rows.push(("文件信息", det.to_string()));
    }
    if let Some(ts) = preview.modified_unix_ms {
        meta_rows.push(("修改时间", format_unix_ms_utc8_or_utc(ts)));
    }
    if let Some(rev) = &preview.revision {
        let short = &rev.as_str()[..rev.as_str().len().min(20)];
        meta_rows.push(("内容摘要", short.to_string()));
    }

    let mut meta_grid = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .w_full()
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(p.sidebar_bg)
        .border_1()
        .border_color(p.border);

    for (k, v) in meta_rows {
        meta_grid = meta_grid.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .text_size(px(12.0))
                .child(div().flex_none().text_color(p.text_secondary).child(k))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(p.text_primary)
                        .child(v),
                ),
        );
    }

    div()
        .flex()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.0))
                .w(px(460.0))
                .max_w_full()
                .p(px(24.0))
                .rounded(px(12.0))
                .bg(p.panel_bg)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(52.0))
                        .rounded(px(12.0))
                        .bg(p.accent_soft)
                        .child(Icon::new(cat_icon).size(px(26.0)).text_color(cat_color)),
                )
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(filename),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(p.hover_bg)
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .child(format_label.to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(relative(1.5))
                        .text_color(p.text_secondary)
                        .child(reason.to_string()),
                )
                .child(meta_grid)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .mt(px(4.0))
                        .when(preview.allow_system_open, |el| {
                            el.child(
                                Button::new("fp-card-open-system")
                                    .primary()
                                    .small()
                                    .icon(IconName::ExternalLink)
                                    .label("用系统默认应用打开")
                                    .on_click(move |_, _, cx| {
                                        cx.open_with_system(Path::new(&canonical_open));
                                    }),
                            )
                        })
                        .child(
                            Button::new("fp-card-reveal")
                                .outline()
                                .small()
                                .icon(Icon::new(AssetIconName::FolderSearch))
                                .label("在资源管理器中显示")
                                .on_click(move |_, _, cx| {
                                    cx.reveal_path(Path::new(&canonical_reveal));
                                }),
                        ),
                ),
        )
        .into_any_element()
}

/// Formats a Unix millisecond timestamp into a compact `YYYY-MM-DD HH:MM UTC` string with zero external deps.
pub(crate) fn format_unix_ms_utc8_or_utc(unix_ms: i64) -> String {
    let total_secs = unix_ms.div_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;

    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02} UTC")
}

/// Concise status bar summary for the currently open file preview.
pub(crate) fn file_preview_status_summary(fp: &FilePreviewSession) -> SharedString {
    let size = format_file_size(fp.preview.size_bytes);
    let text = match &fp.preview.content {
        FilePreviewContent::Image {
            format, dimensions, ..
        } => {
            if let Some(d) = dimensions {
                format!(
                    "{} · {} × {} · {} · {}",
                    format.label(),
                    d.width,
                    d.height,
                    size,
                    fp.image_zoom.label()
                )
            } else {
                format!("{} · {} · 只读预览", format.label(), size)
            }
        }
        FilePreviewContent::Text {
            language_label,
            total_lines,
            encoding_label,
            table,
            ..
        } => {
            if let Some(t) = table {
                format!(
                    "{language_label} · {} 列 × {} 行 · {size} · {encoding_label}",
                    t.column_count, t.total_rows
                )
            } else {
                format!("{language_label} · {total_lines} 行 · {size} · {encoding_label}")
            }
        }
        FilePreviewContent::Archive {
            format_label,
            total_entries,
            ..
        } => format!("{format_label} · {total_entries} 项 · {size}"),
        FilePreviewContent::Unsupported { format_label, .. } => {
            format!("{format_label} · {size} · 只读元信息")
        }
    };
    text.into()
}
