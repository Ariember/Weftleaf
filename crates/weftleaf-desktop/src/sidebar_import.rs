//! External drag-and-drop import into the left sidebar file tree.
//!
//! All filesystem writes are delegated to `weftleafd` via [`ServiceClientHandle::import_files`]
//! so path security, collision avoidance, symlink rejection, and incremental indexing remain
//! unified on the daemon side.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, Div, ExternalPaths, FontWeight, ParentElement as _, Styled as _, Window, div, px,
};
use weftleaf_core::{ImportFilesRequest, ImportFilesResponse};

use crate::icons::{WeftleafIcon, icon_size, sized_icon};
use crate::theme::{radius, ui_rem};
use crate::ui::elevation;
use crate::view_models::ancestor_dirs;
use crate::views::WeftleafApp;

/// Maximum concurrent sidebar drag-and-drop import jobs so bursts cannot saturate IPC.
const MAX_CONCURRENT_FILE_IMPORTS: usize = 2;

/// Live hover state while an OS file drag (`ExternalPaths`) is positioned over the sidebar file area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarDropHover {
    /// Target vault-relative folder (`""` for the vault root).
    pub target_dir: String,
    /// Number of top-level external items in the active drag payload.
    pub item_count: usize,
}

/// Extracts valid UTF-8 local filesystem paths from GPUI's `ExternalPaths` drag payload.
pub fn extract_drop_source_paths(paths: &ExternalPaths) -> Vec<String> {
    paths
        .paths()
        .iter()
        .filter_map(|p| p.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Human-readable destination label shown in the drag-over indicator card.
pub fn drop_target_label(target_dir: &str, vault_name: Option<&str>) -> String {
    if target_dir.is_empty() {
        match vault_name.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => format!("根目录（{name}）"),
            None => "笔记库根目录".to_string(),
        }
    } else {
        format!("{target_dir}/")
    }
}

/// Primary headline shown on the floating drop indicator card.
pub fn format_drop_banner_title(item_count: usize, has_vault: bool) -> String {
    if !has_vault {
        return "请先打开笔记目录后再拖入".to_string();
    }
    if item_count == 0 {
        "松开以导入项目".to_string()
    } else {
        format!("松开以导入 {item_count} 个项目")
    }
}

/// Formats a concise, honest status notice summarizing an `ImportFilesResponse`.
pub fn format_import_summary(res: &ImportFilesResponse) -> String {
    let dest = if res.target_relative_dir.is_empty() {
        "根目录".to_string()
    } else {
        format!("{}/", res.target_relative_dir)
    };
    let file_count = res.imported.len();
    let dir_count = res.created_dirs.len();
    let skipped_count = res.skipped.len();

    let mut summary = if file_count == 0 && dir_count == 0 {
        if let Some(first) = res.skipped.first() {
            if skipped_count == 1 {
                format!("未导入 {}：{}", first.source_name, first.reason)
            } else {
                format!(
                    "未导入任何文件：已跳过 {skipped_count} 项（{}：{}）",
                    first.source_name, first.reason
                )
            }
        } else {
            "未检测到可导入的文件".to_string()
        }
    } else if file_count == 1 && dir_count == 0 {
        let entry = &res.imported[0];
        let name = entry
            .relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&entry.relative_path);
        if entry.renamed {
            format!("已导入至 {dest}（存在同名文件，已自动重命名为 {name}）")
        } else {
            format!("已导入 {name} 至 {dest}")
        }
    } else if file_count == 0 {
        format!("已在 {dest} 导入 {dir_count} 个文件夹")
    } else {
        let renamed_count = res.imported.iter().filter(|e| e.renamed).count();
        let mut base = if dir_count > 0 {
            format!("已导入 {file_count} 个文件、{dir_count} 个文件夹至 {dest}")
        } else {
            format!("已导入 {file_count} 个文件至 {dest}")
        };
        if renamed_count > 0 {
            base.push_str(&format!("（其中 {renamed_count} 个已自动重命名）"));
        }
        base
    };

    if (file_count > 0 || dir_count > 0)
        && let Some(first) = res.skipped.first()
    {
        summary.push_str(&format!(
            "；已跳过 {skipped_count} 项（{}：{}）",
            first.source_name, first.reason
        ));
    }

    summary
}

/// Opens the imported file automatically only when the workspace currently has no open file
/// and the user dropped a single file, avoiding disruption while editing another note.
pub fn should_auto_open_imported_file(
    active_path: Option<&str>,
    res: &ImportFilesResponse,
) -> Option<String> {
    if active_path.is_none() && res.imported.len() == 1 && res.created_dirs.is_empty() {
        Some(res.imported[0].relative_path.clone())
    } else {
        None
    }
}

impl WeftleafApp {
    /// Updates the live drag-over hover state only when it changes.
    pub(crate) fn update_sidebar_drop_hover(
        &mut self,
        next: Option<SidebarDropHover>,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_drop_hover != next {
            self.sidebar_drop_hover = next;
            cx.notify();
        }
    }

    /// Clears any active sidebar drag-over visual state.
    pub(crate) fn clear_sidebar_drop_hover(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_drop_hover.take().is_some() {
            cx.notify();
        }
    }

    /// Handles external OS files/folders dropped onto the sidebar file list or a specific folder.
    pub(crate) fn handle_sidebar_external_drop(
        &mut self,
        paths: &ExternalPaths,
        target_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_drop_hover = None;

        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            self.info_notice = Some("请先打开一个笔记目录，再拖拽导入文件".to_string());
            cx.notify();
            return;
        };

        if self.active_file_imports >= MAX_CONCURRENT_FILE_IMPORTS {
            self.info_notice = Some("已有文件正在导入，请稍候再试".to_string());
            cx.notify();
            return;
        }

        let source_paths = extract_drop_source_paths(paths);
        if source_paths.is_empty() {
            self.info_notice = Some("未检测到可导入的本地文件路径".to_string());
            cx.notify();
            return;
        }

        let total_items = source_paths.len();
        let client = self.service_client.clone();
        self.active_file_imports = self.active_file_imports.saturating_add(1);
        self.banner_error = None;
        self.info_notice = Some(format!("正在导入 {total_items} 个项目…"));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let outcome = client
                .import_files(ImportFilesRequest {
                    vault_id,
                    target_relative_dir: target_dir.clone(),
                    source_paths,
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.active_file_imports = view.active_file_imports.saturating_sub(1);
                match outcome {
                    Ok(res) => {
                        let same_vault = view.vault.as_ref().map(|v| v.vault_id) == Some(vault_id);
                        if same_vault {
                            if !res.imported.is_empty() || !res.created_dirs.is_empty() {
                                // Expand the destination directory and its ancestors so imported
                                // items become visible right away.
                                if !res.target_relative_dir.is_empty() {
                                    for anc in ancestor_dirs(&res.target_relative_dir) {
                                        view.file_tree.set_expanded(&anc, true);
                                    }
                                    view.file_tree.set_expanded(&res.target_relative_dir, true);
                                    view.current_dir = res.target_relative_dir.clone();
                                } else {
                                    view.current_dir.clear();
                                }
                                view.refresh_file_tree(window, cx);
                                if !view.sidebar_filter_input.read(cx).value().trim().is_empty() {
                                    view.run_sidebar_filter(window, cx);
                                }
                                if res.imported.iter().any(|entry| entry.is_markdown) {
                                    view.load_vault_tags(vault_id, window, cx);
                                }
                            }
                            if let Some(path) =
                                should_auto_open_imported_file(view.active_path(), &res)
                            {
                                view.request_open_path(path, None, true, window, cx);
                            }
                        }
                        view.banner_error = None;
                        view.info_notice = Some(format_import_summary(&res));
                    }
                    Err(err) => {
                        if err.code == weftleaf_core::ErrorCode::TransportDisconnected {
                            view.refresh_browsed_directory(vault_id, &target_dir, window, cx);
                        }
                        view.info_notice = None;
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Renders the non-blocking visual drop-zone overlay above the sidebar file list while an
    /// external file drag hovers over it. Because this overlay attaches no mouse listeners or
    /// cursor overrides, GPUI creates no hitbox for it and all drop/drag events pass straight
    /// through to the folder rows and scroll container beneath.
    pub(crate) fn render_sidebar_drop_overlay(
        &self,
        hover: &SidebarDropHover,
        is_empty_tree: bool,
    ) -> Div {
        let p = self.palette;
        let has_vault = self.vault.is_some();
        let targeting_folder = has_vault && !hover.target_dir.is_empty();
        let vault_name = self.vault.as_ref().map(|v| v.display_name.as_str());
        let title = format_drop_banner_title(hover.item_count, has_vault);
        let target_text = drop_target_label(&hover.target_dir, vault_name);

        let badge_icon = if !has_vault || targeting_folder {
            WeftleafIcon::FolderOpen
        } else {
            WeftleafIcon::FilePlus
        };

        let card = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(9.0))
            .px(px(10.0))
            .py(px(9.0))
            .rounded(radius::MD)
            .bg(p.surface)
            .border_1()
            .border_color(if has_vault {
                p.accent.opacity(0.6)
            } else {
                p.border
            })
            .shadow(elevation::hovering(&p))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .size(px(30.0))
                    .items_center()
                    .justify_center()
                    .rounded(radius::SM)
                    .bg(if has_vault { p.accent_soft } else { p.hover_bg })
                    .child(
                        sized_icon(badge_icon, icon_size::INLINE).text_color(if has_vault {
                            p.accent
                        } else {
                            p.text_secondary
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_rem(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .when(has_vault, |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_rem(11.0))
                                .text_color(p.accent)
                                .child(format!("目标：{target_text}")),
                        )
                    }),
            );

        let center_card = !has_vault || (is_empty_tree && !targeting_folder);

        div()
            .absolute()
            .inset_0()
            .rounded(radius::MD)
            .border_dashed()
            .when(!has_vault, |el| {
                el.border_2()
                    .border_color(p.border)
                    .bg(p.sidebar_bg.opacity(0.76))
            })
            .when(has_vault && !targeting_folder, |el| {
                el.border_2()
                    .border_color(p.accent)
                    .bg(p.accent_soft.opacity(if p.is_dark { 0.36 } else { 0.32 }))
            })
            .when(targeting_folder, |el| {
                el.border_1().border_color(p.accent.opacity(0.45))
            })
            .flex()
            .flex_col()
            .p(px(8.0))
            .when(center_card, |el| el.items_center().justify_center())
            .when(!center_card, |el| el.justify_end())
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use weftleaf_core::{ImportedFileEntry, SkippedImportEntry, VaultId};

    use super::*;

    #[test]
    fn extracts_non_empty_unicode_paths_from_external_drag() {
        let ext = ExternalPaths(
            [
                PathBuf::from(r"C:\Users\demo\笔记.md"),
                PathBuf::from(""),
                PathBuf::from(r"D:\资料\示例文件夹"),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            extract_drop_source_paths(&ext),
            vec![
                r"C:\Users\demo\笔记.md".to_string(),
                r"D:\资料\示例文件夹".to_string()
            ]
        );
    }

    #[test]
    fn formats_drop_target_labels_and_titles_for_root_folder_and_no_vault() {
        assert_eq!(
            drop_target_label("", Some("demo-vault")),
            "根目录（demo-vault）"
        );
        assert_eq!(drop_target_label("", None), "笔记库根目录");
        assert_eq!(
            drop_target_label("notes/sub", Some("demo-vault")),
            "notes/sub/"
        );

        assert_eq!(
            format_drop_banner_title(2, false),
            "请先打开笔记目录后再拖入"
        );
        assert_eq!(format_drop_banner_title(0, true), "松开以导入项目");
        assert_eq!(format_drop_banner_title(1, true), "松开以导入 1 个项目");
        assert_eq!(format_drop_banner_title(5, true), "松开以导入 5 个项目");
    }

    #[test]
    fn formats_import_summary_for_single_renamed_batch_and_skipped_cases() {
        let single_renamed = ImportFilesResponse {
            vault_id: VaultId::new(),
            target_relative_dir: "notes".to_string(),
            imported: vec![ImportedFileEntry {
                relative_path: "notes/hello-1.md".to_string(),
                byte_len: 42,
                renamed: true,
                is_markdown: true,
            }],
            created_dirs: vec![],
            skipped: vec![],
        };
        assert_eq!(
            format_import_summary(&single_renamed),
            "已导入至 notes/（存在同名文件，已自动重命名为 hello-1.md）"
        );
        assert_eq!(
            should_auto_open_imported_file(None, &single_renamed),
            Some("notes/hello-1.md".to_string())
        );
        assert_eq!(
            should_auto_open_imported_file(Some("notes/other.md"), &single_renamed),
            None
        );

        let batch_with_skipped = ImportFilesResponse {
            vault_id: VaultId::new(),
            target_relative_dir: String::new(),
            imported: vec![
                ImportedFileEntry {
                    relative_path: "a.md".to_string(),
                    byte_len: 10,
                    renamed: false,
                    is_markdown: true,
                },
                ImportedFileEntry {
                    relative_path: "b-1.png".to_string(),
                    byte_len: 20,
                    renamed: true,
                    is_markdown: false,
                },
            ],
            created_dirs: vec!["docs".to_string()],
            skipped: vec![SkippedImportEntry {
                source_name: ".git".to_string(),
                reason: "跳过内部保留目录".to_string(),
            }],
        };
        assert_eq!(
            format_import_summary(&batch_with_skipped),
            "已导入 2 个文件、1 个文件夹至 根目录（其中 1 个已自动重命名）；已跳过 1 项（.git：跳过内部保留目录）"
        );
        assert_eq!(
            should_auto_open_imported_file(None, &batch_with_skipped),
            None
        );

        let all_skipped = ImportFilesResponse {
            vault_id: VaultId::new(),
            target_relative_dir: "notes".to_string(),
            imported: vec![],
            created_dirs: vec![],
            skipped: vec![SkippedImportEntry {
                source_name: "same.md".to_string(),
                reason: "文件已在目标目录中".to_string(),
            }],
        };
        assert_eq!(
            format_import_summary(&all_skipped),
            "未导入 same.md：文件已在目标目录中"
        );
    }
}
