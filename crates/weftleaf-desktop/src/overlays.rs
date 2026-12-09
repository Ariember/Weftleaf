//! Keyboard-driven overlays (Quick Open `Ctrl+P`, Global Search `Ctrl+Shift+F`,
//! Command Palette `Ctrl+Shift+P`, Ambiguous Link Chooser, and Unresolved Link Creator).

use std::sync::Arc;

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, Context, FontWeight, ImageSource, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ObjectFit, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, div, img, px,
};
use weftleaf_core::{
    ExistingPropertyShape, ImageDimensions, ResolvedLinkTarget, SearchHit, ShortcutSettings,
    find_existing_frontmatter_property, format_file_size, format_property_yaml_preview,
    validate_property_key,
};

use crate::ai_bindings_ui::format_relative_time_zh;
use crate::commands::effective_shortcut_label_compact;
use crate::doc_ops::{
    DiffLineKind, PROPERTY_PRESETS, build_note_property_value, compute_line_diff,
    display_folder_label, filtered_move_folders, format_snapshot_reason,
};
use crate::icons::{WeftleafIcon, sized_icon};
use crate::theme::{WeftleafPalette, radius, resolve_mono_font, ui_rem};
use crate::ui::{HoverFill, Segmented, elevation, motion};
use crate::vault_manager::VaultManagerPage;
use crate::view_models::{
    ActiveOverlay, AddPropertyModalState, ImageLightboxState, MergeNoteModalState,
    MoveDocumentModalState, PropertyValueKind, VersionHistoryModalState, VersionHistoryViewMode,
    ViewMode,
};
use crate::views::{WeftleafApp, display_note_name};

/// Header height reserved above the image inside the lightbox modal.
const LIGHTBOX_HEADER_HEIGHT: f32 = 44.0;
/// Total horizontal margin (left + right) around the lightbox image so blank backdrop stays clickable.
const LIGHTBOX_HORIZONTAL_MARGIN: f32 = 80.0;
/// Total vertical margin (top gap + bottom breathing room) around the lightbox image.
const LIGHTBOX_VERTICAL_MARGIN: f32 = 40.0;
/// Maximum upscale factor for smaller images inside the lightbox so icons stay crisp.
const LIGHTBOX_MAX_UPSCALE: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommandId {
    QuickOpen,
    QuickCapture,
    GlobalSearch,
    NewNote,
    NewCanvas,
    NewTab,
    CloseTab,
    CloseOtherTabs,
    TogglePinTab,
    NextTab,
    PrevTab,
    SaveNote,
    AddNoteProperty,
    ExportPdf,
    OpenVault,
    ManageVaults,
    ToggleSidebar,
    ToggleInspector,
    ToggleGraph,
    ModeReading,
    ModeSource,
    ModePreview,
    SplitRight,
    SplitDown,
    OpenInNewWindow,
    FocusNextPane,
    CloseSplitPane,
    ToggleMermaidMode,
    CycleTheme,
    OpenSettings,
    OpenShortcutsSettings,
    OpenAiMemoryBindings,
    OpenCloudSyncSettings,
    TriggerCloudSync,
    OpenBackupSettings,
    CreateBackupNow,
    CheckForUpdates,
    TriggerIndexScan,
    RebuildIndex,
    RefreshDaemon,
    QuitAll,
}

pub struct PaletteCommandEntry {
    pub id: PaletteCommandId,
    pub shortcut_id: &'static str,
    pub label: &'static str,
    pub keywords: &'static str,
}

pub const PALETTE_COMMANDS: &[PaletteCommandEntry] = &[
    PaletteCommandEntry {
        id: PaletteCommandId::QuickOpen,
        shortcut_id: "quick_open",
        label: "快速打开笔记或标题",
        keywords: "quick open file note jump search 快速打开 跳转 搜索",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::QuickCapture,
        shortcut_id: "quick_capture",
        label: "打开离线闪念收件箱",
        keywords: "quick capture inbox fleeting thought note 闪念 收件箱 速记 灵感",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::GlobalSearch,
        shortcut_id: "global_search",
        label: "全库全文搜索",
        keywords: "search find fts 全库 搜索 检索",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NewNote,
        shortcut_id: "new_document",
        label: "新建 Markdown 笔记",
        keywords: "new note create 新建 笔记",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NewCanvas,
        shortcut_id: "new_canvas",
        label: "新建空白白板 (.canvas)",
        keywords: "new canvas board whiteboard infinite 新建 白板 画布 无限",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NewTab,
        shortcut_id: "new_tab",
        label: "新建空白标签页",
        keywords: "new tab open 新建 空白 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CloseTab,
        shortcut_id: "close_tab",
        label: "关闭当前标签页",
        keywords: "close tab 关闭 当前 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CloseOtherTabs,
        shortcut_id: "close_other_tabs",
        label: "关闭其他标签页",
        keywords: "close other tabs 关闭 其他 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::TogglePinTab,
        shortcut_id: "toggle_pin_tab",
        label: "锁定 / 取消锁定当前标签页",
        keywords: "pin unpin lock tab 锁定 固定 取消锁定 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::NextTab,
        shortcut_id: "next_tab",
        label: "切换到下一个标签页",
        keywords: "next tab switch 下一个 切换 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::PrevTab,
        shortcut_id: "prev_tab",
        label: "切换到上一个标签页",
        keywords: "prev previous tab switch 上一个 切换 标签页",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::SaveNote,
        shortcut_id: "save_document",
        label: "保存当前笔记",
        keywords: "save write 保存",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::AddNoteProperty,
        shortcut_id: "add_note_property",
        label: "增加笔记属性 (YAML Frontmatter)",
        keywords: "property frontmatter metadata yaml tags aliases 属性 元数据 增加 添加",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ExportPdf,
        shortcut_id: "export_pdf",
        label: "导出当前笔记为 PDF",
        keywords: "export pdf print document 导出 打印 文档",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenVault,
        shortcut_id: "open_vault",
        label: "打开笔记目录",
        keywords: "open vault folder directory 打开 目录 笔记库",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ManageVaults,
        shortcut_id: "manage_vaults",
        label: "管理笔记库 / 切换仓库",
        keywords: "vault switcher manage create local vault 笔记库 仓库 管理 切换 新建",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleSidebar,
        shortcut_id: "toggle_sidebar",
        label: "切换侧栏",
        keywords: "sidebar toggle files tags 侧栏 导航",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleInspector,
        shortcut_id: "toggle_inspector",
        label: "切换大纲预览面板",
        keywords: "inspector outline toc 大纲 目录 预览 右侧",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleGraph,
        shortcut_id: "toggle_graph",
        label: "打开 / 切换关系图谱",
        keywords: "graph network relation links 关系 图谱 网络 链接",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ModeReading,
        shortcut_id: "mode_reading",
        label: "视图：阅读视图",
        keywords: "reading view mode readonly copy 阅读 视图 只读 复制",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ModeSource,
        shortcut_id: "mode_source",
        label: "视图：源码模式",
        keywords: "source edit mode raw markdown 源码 模式 编辑",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ModePreview,
        shortcut_id: "mode_preview",
        label: "视图：实时阅览",
        keywords: "preview live edit markdown 预览 实时阅览 编辑",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::SplitRight,
        shortcut_id: "split_right",
        label: "左右分屏",
        keywords: "split right horizontal pane 左右 分屏 窗格",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::SplitDown,
        shortcut_id: "split_down",
        label: "上下分屏",
        keywords: "split down vertical pane 上下 分屏 窗格",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenInNewWindow,
        shortcut_id: "open_in_new_window",
        label: "在新窗口中打开",
        keywords: "open new window popout 新窗口 独立 窗口",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::FocusNextPane,
        shortcut_id: "focus_next_pane",
        label: "切换到下一个分屏窗格",
        keywords: "focus next pane split 切换 分屏 窗格",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CloseSplitPane,
        shortcut_id: "close_split_pane",
        label: "关闭当前分屏窗格",
        keywords: "close split pane 关闭 分屏 窗格",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::ToggleMermaidMode,
        shortcut_id: "toggle_mermaid_mode",
        label: "切换 Mermaid 图表 / 源码显示",
        keywords: "mermaid diagram source chart code 图表 源码 流程图 时序图 切换",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CycleTheme,
        shortcut_id: "cycle_theme",
        label: "切换主题",
        keywords: "theme light dark system 主题 深色 浅色",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenSettings,
        shortcut_id: "open_settings",
        label: "打开管理面板 / 软件设置",
        keywords: "settings config preferences options management 管理面板 设置 偏好 配置 诊断",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenShortcutsSettings,
        shortcut_id: "open_shortcuts_settings",
        label: "自定义快捷键与全局开关",
        keywords: "shortcuts hotkeys keybindings 快捷键 热键 自定义 开关",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenAiMemoryBindings,
        shortcut_id: "open_ai_memory_bindings",
        label: "配置 AI 记忆绑定与 MCP 客户端",
        keywords: "ai mcp codex binding project agents memory 记忆 绑定 客户端 配置 复制",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenCloudSyncSettings,
        shortcut_id: "open_cloud_sync_settings",
        label: "打开云同步、WebDAV 与冲突恢复中心",
        keywords: "cloud sync webdav pair conflict recovery attachment cache 云同步 配对 冲突 恢复 附件 缓存",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::TriggerCloudSync,
        shortcut_id: "trigger_cloud_sync",
        label: "立即同步当前笔记库（云同步 / WebDAV）",
        keywords: "cloud sync webdav now push pull 立即 同步 云同步",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::OpenBackupSettings,
        shortcut_id: "open_backup_settings",
        label: "打开备份与恢复设置",
        keywords: "backup restore zip webdav schedule retention 备份 恢复 定时 轮转 压缩包",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CreateBackupNow,
        shortcut_id: "create_backup_now",
        label: "立即备份当前笔记库",
        keywords: "backup now zip export snapshot webdav 立即 备份 导出 快照",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::CheckForUpdates,
        shortcut_id: "check_for_updates",
        label: "检查软件更新",
        keywords: "update upgrade release version check 更新 升级 检查 版本",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::TriggerIndexScan,
        shortcut_id: "trigger_index_scan",
        label: "增量扫描当前库",
        keywords: "index scan rescan 增量 扫描 索引",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::RebuildIndex,
        shortcut_id: "rebuild_index",
        label: "重建索引",
        keywords: "index rebuild fts 重建 索引",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::RefreshDaemon,
        shortcut_id: "refresh_daemon",
        label: "重新连接后台服务",
        keywords: "daemon status reconnect 后台 状态 重连",
    },
    PaletteCommandEntry {
        id: PaletteCommandId::QuitAll,
        shortcut_id: "quit_all",
        label: "完全退出 Weftleaf（停止后台服务）",
        keywords: "quit exit stop daemon tray 退出 关闭 停止 后台 托盘",
    },
];

pub fn filter_palette_commands_with_shortcuts(
    query: &str,
    shortcuts: &ShortcutSettings,
) -> Vec<&'static PaletteCommandEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return PALETTE_COMMANDS.iter().collect();
    }
    let parts: Vec<&str> = q.split_whitespace().collect();
    PALETTE_COMMANDS
        .iter()
        .filter(|cmd| {
            let active_shortcut =
                effective_shortcut_label_compact(shortcuts, cmd.shortcut_id).unwrap_or_default();
            let hay = format!("{} {} {}", cmd.label, active_shortcut, cmd.keywords).to_lowercase();
            parts.iter().all(|part| hay.contains(part))
        })
        .collect()
}

#[cfg(test)]
pub fn filter_palette_commands(query: &str) -> Vec<&'static PaletteCommandEntry> {
    filter_palette_commands_with_shortcuts(query, &ShortcutSettings::default())
}

impl WeftleafApp {
    pub(crate) fn execute_palette_command(
        &mut self,
        cmd: PaletteCommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_overlay = None;
        match cmd {
            PaletteCommandId::QuickOpen => self.open_quick_open(window, cx),
            PaletteCommandId::QuickCapture => self.open_quick_capture(window, cx),
            PaletteCommandId::GlobalSearch => self.open_global_search(None, window, cx),
            PaletteCommandId::NewNote => self.create_untitled_note(window, cx),
            PaletteCommandId::NewCanvas => self.create_untitled_canvas(window, cx),
            PaletteCommandId::NewTab => self.request_new_empty_tab(window, cx),
            PaletteCommandId::CloseTab => self.request_close_active_tab(window, cx),
            PaletteCommandId::CloseOtherTabs => {
                if let Some(active_id) = self.tabs.active_id() {
                    self.request_close_other_tabs(active_id, window, cx);
                }
            }
            PaletteCommandId::TogglePinTab => {
                if let Some(active_id) = self.tabs.active_id() {
                    self.toggle_pin_tab(active_id, cx);
                }
            }
            PaletteCommandId::NextTab => self.cycle_tab(1, window, cx),
            PaletteCommandId::PrevTab => self.cycle_tab(-1, window, cx),
            PaletteCommandId::SaveNote => self.save_active_document(false, window, cx),
            PaletteCommandId::AddNoteProperty => self.open_add_property_dialog(window, cx),
            PaletteCommandId::ExportPdf => self.open_export_pdf_for_active_note(window, cx),
            PaletteCommandId::OpenVault => self.prompt_open_vault(window, cx),
            PaletteCommandId::ManageVaults => {
                self.open_vault_manager(VaultManagerPage::Home, window, cx);
            }
            PaletteCommandId::ToggleSidebar => self.toggle_sidebar(cx),
            PaletteCommandId::ToggleInspector => self.toggle_inspector(cx),
            PaletteCommandId::ToggleGraph => self.toggle_graph_view(window, cx),
            PaletteCommandId::ModeReading => self.set_view_mode(ViewMode::Reading, window, cx),
            PaletteCommandId::ModeSource => self.set_view_mode(ViewMode::Source, window, cx),
            PaletteCommandId::ModePreview => self.set_view_mode(ViewMode::Preview, window, cx),
            PaletteCommandId::SplitRight => {
                self.split_active_pane(crate::split_panes::SplitAxis::Horizontal, window, cx)
            }
            PaletteCommandId::SplitDown => {
                self.split_active_pane(crate::split_panes::SplitAxis::Vertical, window, cx)
            }
            PaletteCommandId::OpenInNewWindow => self.open_active_tab_in_new_window(window, cx),
            PaletteCommandId::FocusNextPane => self.cycle_split_pane(1, window, cx),
            PaletteCommandId::CloseSplitPane => self.request_close_active_split_pane(window, cx),
            PaletteCommandId::ToggleMermaidMode => {
                self.set_mermaid_preview_mode(self.mermaid_preview_mode.toggle(), cx);
            }
            PaletteCommandId::CycleTheme => self.cycle_theme(window, cx),
            PaletteCommandId::OpenSettings => self.open_settings_panel(window, cx),
            PaletteCommandId::OpenShortcutsSettings => self.open_settings_shortcuts(window, cx),
            PaletteCommandId::OpenAiMemoryBindings => self.open_settings_ai_bindings(window, cx),
            PaletteCommandId::OpenCloudSyncSettings => self.open_settings_cloud_sync(window, cx),
            PaletteCommandId::TriggerCloudSync => self.trigger_active_sync_now(window, cx),
            PaletteCommandId::OpenBackupSettings => self.open_settings_backup(window, cx),
            PaletteCommandId::CreateBackupNow => self.trigger_backup_now(window, cx),
            PaletteCommandId::CheckForUpdates => {
                self.open_settings_about_updates(window, cx);
                self.check_for_updates(true, window, cx);
            }
            PaletteCommandId::TriggerIndexScan => self.trigger_active_vault_scan(window, cx),
            PaletteCommandId::RebuildIndex => self.rebuild_active_vault_index(window, cx),
            PaletteCommandId::RefreshDaemon => self.refresh_daemon_status(cx),
            PaletteCommandId::QuitAll => self.request_full_quit(window, cx),
        }
    }

    pub(crate) fn render_active_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let overlay = self.active_overlay.as_ref()?;
        if let ActiveOverlay::ImageLightbox(lightbox) = overlay {
            return Some(self.render_image_lightbox_overlay(lightbox, window, cx));
        }
        let p = self.palette;

        let is_centered_modal = matches!(
            overlay,
            ActiveOverlay::Settings
                | ActiveOverlay::VaultManager
                | ActiveOverlay::QuickCapture
                | ActiveOverlay::RenameDocument { .. }
                | ActiveOverlay::MoveDocument(_)
                | ActiveOverlay::MergeNote(_)
                | ActiveOverlay::VersionHistory(_)
                | ActiveOverlay::AddProperty(_)
                | ActiveOverlay::ConfirmDeleteDocument { .. }
                | ActiveOverlay::ExportPdf(_)
        );
        // Re-key the entrance per overlay kind so switching surfaces replays it.
        let enter_key: &'static str = match overlay {
            ActiveOverlay::QuickOpen => "overlay-enter-quick-open",
            ActiveOverlay::QuickCapture => "overlay-enter-quick-capture",
            ActiveOverlay::GlobalSearch => "overlay-enter-search",
            ActiveOverlay::CommandPalette => "overlay-enter-palette",
            ActiveOverlay::Settings => "overlay-enter-settings",
            ActiveOverlay::VaultManager => "overlay-enter-vault-manager",
            ActiveOverlay::ImageLightbox(_) => "overlay-enter-image-lightbox",
            ActiveOverlay::AmbiguousLink { .. } => "overlay-enter-ambiguous",
            ActiveOverlay::UnresolvedLink { .. } => "overlay-enter-unresolved",
            ActiveOverlay::RenameDocument { .. } => "overlay-enter-rename",
            ActiveOverlay::MoveDocument(_) => "overlay-enter-move",
            ActiveOverlay::MergeNote(_) => "overlay-enter-merge",
            ActiveOverlay::VersionHistory(_) => "overlay-enter-version-history",
            ActiveOverlay::AddProperty(_) => "overlay-enter-add-property",
            ActiveOverlay::ConfirmDeleteDocument { .. } => "overlay-enter-confirm-delete",
            ActiveOverlay::ExportPdf(_) => "overlay-enter-export-pdf",
        };
        let card = match overlay {
            ActiveOverlay::QuickOpen => self.render_quick_open_card(p, cx),
            ActiveOverlay::QuickCapture => self.render_quick_capture_card(p, cx),
            ActiveOverlay::GlobalSearch => self.render_global_search_card(p, cx),
            ActiveOverlay::CommandPalette => self.render_command_palette_card(p, cx),
            ActiveOverlay::Settings => self.render_settings_modal_card(p, cx),
            ActiveOverlay::VaultManager => self.render_vault_manager_modal_card(p, cx),
            ActiveOverlay::ImageLightbox(_) => unreachable!("handled above"),
            ActiveOverlay::AmbiguousLink {
                raw_target,
                candidates,
            } => self.render_ambiguous_link_card(raw_target, candidates, p, cx),
            ActiveOverlay::UnresolvedLink {
                raw_target,
                suggested_path,
            } => self.render_unresolved_link_card(raw_target, suggested_path, p, cx),
            ActiveOverlay::RenameDocument {
                relative_path,
                is_markdown,
                error,
            } => self.render_rename_document_card(
                relative_path,
                *is_markdown,
                error.as_deref(),
                p,
                cx,
            ),
            ActiveOverlay::MoveDocument(state) => self.render_move_document_card(state, p, cx),
            ActiveOverlay::MergeNote(state) => self.render_merge_note_card(state, p, cx),
            ActiveOverlay::VersionHistory(state) => self.render_version_history_card(state, p, cx),
            ActiveOverlay::AddProperty(state) => self.render_add_property_card(state, p, cx),
            ActiveOverlay::ConfirmDeleteDocument { relative_path } => {
                self.render_confirm_delete_card(relative_path, p, cx)
            }
            ActiveOverlay::ExportPdf(dialog) => self.render_export_pdf_card(dialog, p, cx),
        };

        let pdf_conflict_modal = match overlay {
            ActiveOverlay::ExportPdf(dialog) => dialog
                .pending_conflict
                .as_ref()
                .map(|conflict| self.render_export_pdf_conflict_modal(conflict, p, cx)),
            _ => None,
        };

        let scrim_alpha = if is_centered_modal { 0.32 } else { 0.24 };
        // The dialog rises a little further than the top-anchored popovers.
        let rise = if is_centered_modal { 14.0 } else { 8.0 };

        Some(
            div()
                .id("weftleaf-overlay-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_active_overlay(window, cx);
                }))
                // Dimmed scrim fades in underneath the content layer.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(gpui_kit::hsla(0.0, 0.0, 0.0, scrim_alpha))
                        .with_animation(
                            (gpui_kit::ElementId::from(enter_key), "scrim"),
                            motion::enter(),
                            move |el, t| el.bg(gpui_kit::hsla(0.0, 0.0, 0.0, scrim_alpha * t)),
                        ),
                )
                // Content layer keeps the original centring, then floats up into place.
                .child(
                    div()
                        .relative()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .when(is_centered_modal, |el| el.justify_center().py(px(28.0)))
                        .when(!is_centered_modal, |el| el.pt(px(56.0)))
                        .px(px(20.0))
                        .child(card)
                        .with_animation(
                            (gpui_kit::ElementId::from(enter_key), "card"),
                            motion::enter(),
                            move |el, t| el.opacity(t).top(px(rise * (1.0 - t))),
                        ),
                )
                .when_some(pdf_conflict_modal, |el, modal| el.child(modal))
                .into_any_element(),
        )
    }

    fn render_quick_open_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut list = div()
            .id("quick-open-list")
            .flex()
            .flex_col()
            .max_h(px(400.0))
            .gap(px(3.0))
            .overflow_y_scroll();

        if self.quick_open_loading {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("正在检索笔记与标题…"),
            );
        } else if self.quick_open_items.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("未找到匹配的笔记或标题"),
            );
        } else {
            let selected_idx = self
                .quick_open_selected
                .min(self.quick_open_items.len().saturating_sub(1));
            for (idx, item) in self.quick_open_items.iter().enumerate() {
                let rel = item.relative_path.clone();
                let line = item.matched_line;
                let heading_note = item
                    .matched_heading
                    .as_ref()
                    .map(|h| format!("  # {h} (L{})", line.unwrap_or(1)))
                    .unwrap_or_default();
                let tags_str = if item.tags.is_empty() {
                    String::new()
                } else {
                    format!("  #{}", item.tags.join(" #"))
                };

                list = list.child(HoverFill::new(
                    ("qo-item-fill", idx),
                    div()
                        .id(("qo-item", idx))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.active_overlay = None;
                            view.request_open_document_at_line(rel.clone(), line, true, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(ui_rem(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(format!("{}{}", item.title, heading_note)),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.0))
                                .text_color(p.text_secondary)
                                .child(format!("{}{}", item.relative_path, tags_str)),
                        ),
                    if idx == selected_idx {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        div()
            .id("quick-open-card")
            .w(px(600.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if view.quick_open_input.read(cx).is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta {
                    view.quick_open_selected = step_selection_index(
                        view.quick_open_selected,
                        view.quick_open_items.len(),
                        delta,
                    );
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("快速打开"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child("↑↓ 选择 · Enter 打开"),
                            ),
                    )
                    .child(
                        Button::new("qo-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.quick_open_input))
            .child(list)
            .into_any_element()
    }

    fn render_global_search_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut results_el = div()
            .id("global-search-results")
            .flex()
            .flex_col()
            .max_h(px(440.0))
            .gap(px(6.0))
            .overflow_y_scroll();

        if self.search_loading && self.search_hits.is_empty() {
            results_el = results_el.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("正在执行本地 FTS5 词法检索…"),
            );
        } else if self.search_hits.is_empty() {
            results_el = results_el.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child(
                        "输入中文词、英文词或代码符号（如 SourceRevision / 笺织 / C++）开始检索",
                    ),
            );
        } else {
            let selected_idx = self
                .search_selected
                .min(self.search_hits.len().saturating_sub(1));
            for (idx, hit) in self.search_hits.iter().enumerate() {
                results_el = results_el.child(self.render_search_hit_row(
                    idx,
                    hit,
                    idx == selected_idx,
                    p,
                    cx,
                ));
            }
            if let Some(cursor) = self.search_next_cursor.clone() {
                results_el = results_el.child(
                    div().pt(px(4.0)).child(
                        Button::new("search-load-more")
                            .outline()
                            .compact()
                            .label("加载更多结果")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.run_global_search(Some(cursor.clone()), window, cx);
                            })),
                    ),
                );
            }
        }

        let summary_line = if let Some(generation) = self.search_generation {
            format!(
                "共 {} 条命中 · 索引 gen {} · 状态 {}",
                self.search_total_hits,
                generation,
                self.search_freshness
                    .map(|f| f.to_string())
                    .unwrap_or_else(|| "unknown".into())
            )
        } else {
            "本地 FTS5 + 中文单/双字 + 代码符号检索（零模型依赖）".to_string()
        };

        div()
            .id("global-search-card")
            .w(px(740.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if view.search_input.read(cx).is_composing() || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta {
                    view.search_selected =
                        step_selection_index(view.search_selected, view.search_hits.len(), delta);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("全库搜索"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child("↑↓ 选择 · Enter 打开"),
                            ),
                    )
                    .child(
                        Button::new("search-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().child(Input::new(&self.search_input)))
                    .when_some(self.search_tag_filter.clone(), |el, tag| {
                        el.child(
                            Button::new("clear-tag-filter")
                                .outline()
                                .compact()
                                .label(format!("#{tag} ×"))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.search_tag_filter = None;
                                    view.run_global_search(None, window, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(ui_rem(11.0))
                    .text_color(p.text_secondary)
                    .child(summary_line),
            )
            .child(results_el)
            .into_any_element()
    }

    fn render_search_hit_row(
        &self,
        idx: usize,
        hit: &SearchHit,
        is_selected: bool,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let source_id = hit.source_id;
        let revision = hit.revision.clone();
        let range = hit.range;
        let heading_hint = hit.heading_path.last().cloned();
        let heading_bread = if hit.heading_path.is_empty() {
            String::new()
        } else {
            format!(" · {}", hit.heading_path.join(" > "))
        };
        let snippet_el = render_highlighted_snippet(&hit.snippet, &hit.highlight_ranges, p);

        let row = div()
            .id(("search-hit", idx))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .px(px(12.0))
            .py(px(10.0))
            .rounded(radius::MD)
            .border_1()
            .border_color(if is_selected {
                p.accent
            } else {
                p.border_subtle
            })
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.active_overlay = None;
                view.verify_and_open_indexed_location(
                    source_id,
                    revision.clone(),
                    range,
                    heading_hint.clone(),
                    window,
                    cx,
                );
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ui_rem(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(hit.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.0))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "L{}-L{} · {}",
                                hit.range.start_line,
                                hit.range.end_line,
                                if hit.truncated { "节选" } else { "完整块" }
                            )),
                    ),
            )
            .child(
                div()
                    .text_size(ui_rem(11.0))
                    .text_color(p.text_secondary)
                    .child(format!("{}{heading_bread}", hit.relative_path)),
            )
            .child(snippet_el);
        let base_bg = if is_selected { p.selected_bg } else { p.canvas };
        HoverFill::new(("search-hit-fill", idx), row, base_bg, p.hover_bg).into_any_element()
    }

    fn render_command_palette_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let query = self.command_input.read(cx).value().to_string();
        let filtered = filter_palette_commands_with_shortcuts(&query, &self.user_config.shortcuts);

        let mut list = div()
            .id("cmd-palette-list")
            .flex()
            .flex_col()
            .max_h(px(380.0))
            .gap(px(2.0))
            .overflow_y_scroll();

        let filtered_len = filtered.len();
        let selected_idx = self.command_selected.min(filtered_len.saturating_sub(1));
        if filtered.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(10.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("无匹配命令"),
            );
        } else {
            for (idx, cmd) in filtered.into_iter().enumerate() {
                let cmd_id = cmd.id;
                let shortcut_badge =
                    effective_shortcut_label_compact(&self.user_config.shortcuts, cmd.shortcut_id);
                list = list.child(HoverFill::new(
                    ("cmd-item-fill", idx),
                    div()
                        .id(("cmd-item", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.execute_palette_command(cmd_id, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(ui_rem(13.0))
                                .text_color(p.text_primary)
                                .child(cmd.label),
                        )
                        .when_some(shortcut_badge, |el, badge| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(radius::XS)
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(badge),
                            )
                        }),
                    if idx == selected_idx {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        div()
            .id("command-palette-card")
            .w(px(560.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if view.command_input.read(cx).is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta {
                    let q = view.command_input.read(cx).value().to_string();
                    let count =
                        filter_palette_commands_with_shortcuts(&q, &view.user_config.shortcuts)
                            .len();
                    view.command_selected =
                        step_selection_index(view.command_selected, count, delta);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(ui_rem(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("命令面板"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child("↑↓ 选择 · Enter 执行"),
                            ),
                    )
                    .child(
                        Button::new("cmd-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.command_input))
            .child(list)
            .into_any_element()
    }

    fn render_ambiguous_link_card(
        &self,
        raw_target: &str,
        candidates: &[ResolvedLinkTarget],
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut list = div().flex().flex_col().gap(px(4.0));
        for (idx, cand) in candidates.iter().enumerate() {
            let rel = cand.relative_path.clone();
            let line = cand.heading_line;
            let title = cand.title.clone().unwrap_or_else(|| rel.clone());
            list = list.child(HoverFill::new(
                ("ambig-cand-fill", idx),
                div()
                    .id(("ambig-cand", idx))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .border_1()
                    .border_color(p.border_subtle)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.active_overlay = None;
                        view.request_open_document_at_line(rel.clone(), line, true, window, cx);
                    }))
                    .child(
                        div()
                            .text_size(ui_rem(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.0))
                            .text_color(p.text_secondary)
                            .child(cand.relative_path.clone()),
                    ),
                p.canvas,
                p.hover_bg,
            ));
        }

        div()
            .id("ambig-link-card")
            .w(px(520.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.status_warn_border)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(ui_rem(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.status_warn)
                    .child(format!("存在多个同名候选：[[{raw_target}]]")),
            )
            .child(
                div()
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child("Weftleaf 不会随机选择同名笔记，请明确选择目标路径："),
            )
            .child(list)
            .child(
                div().flex().flex_row().justify_end().child(
                    Button::new("ambig-cancel")
                        .ghost()
                        .compact()
                        .label("取消")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_active_overlay(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_unresolved_link_card(
        &self,
        raw_target: &str,
        suggested_path: &str,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let create_path = suggested_path.to_string();
        div()
            .id("unresolved-link-card")
            .w(px(480.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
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
                    .text_size(ui_rem(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(format!("目标笔记尚未存在：[[{raw_target}]]")),
            )
            .child(
                div()
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child(format!("是否立即在当前库中创建 `{suggested_path}`？")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("create-unresolved-note")
                            .primary()
                            .compact()
                            .label("创建并打开")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.active_overlay = None;
                                view.create_and_open_note_at_path(create_path.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("cancel-unresolved-note")
                            .ghost()
                            .compact()
                            .label("取消")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_rename_document_card(
        &self,
        relative_path: &str,
        is_markdown: bool,
        error: Option<&str>,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == weftleaf_core::VaultKind::Memory);
        let title = if is_memory_vault && is_markdown {
            "重命名记忆条目"
        } else if is_markdown {
            "重命名笔记"
        } else {
            "重命名文件"
        };
        let subtitle = if is_memory_vault && is_markdown {
            "将同时更新记忆文件名和正文中的首个一级标题（# 标题），保留原有目录与扩展名。"
        } else if is_markdown {
            "仅更新笔记标题与文件名，不会修改正文内容，保留原有目录与扩展名。"
        } else {
            "将修改当前文件名称，保留原有目录与扩展名。"
        };

        div()
            .id("rename-document-card")
            .w(px(460.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(18.0))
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
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(ui_rem(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child(subtitle),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(format!("当前路径：{relative_path}")),
                    ),
            )
            .child(Input::new(&self.rename_modal_input))
            .when_some(error, |el, msg| {
                el.child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.status_err)
                        .child(msg.to_string()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("rename-doc-cancel")
                            .ghost()
                            .compact()
                            .label("取消")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    )
                    .child(
                        Button::new("rename-doc-confirm")
                            .primary()
                            .compact()
                            .label("确认重命名")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.confirm_rename_dialog(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_move_document_card(
        &self,
        state: &MoveDocumentModalState,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let query = self.move_modal_input.read(cx).value().to_string();
        let options = filtered_move_folders(&state.folders, &query);
        let selected_idx = state.selected.min(options.len().saturating_sub(1));
        let source_rel = state.relative_path.clone();

        let mut list = div()
            .id("move-folder-list")
            .flex()
            .flex_col()
            .max_h(px(320.0))
            .gap(px(3.0))
            .overflow_y_scroll();

        if state.loading {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("正在加载笔记库文件夹…"),
            );
        } else if options.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("未找到匹配的文件夹，可输入有效相对路径（如 归档/2026）自动创建"),
            );
        } else {
            for (idx, opt) in options.iter().enumerate() {
                let target_dir = opt.target_dir().to_string();
                let create_new = opt.is_create_new();
                let is_current = !create_new && target_dir.eq_ignore_ascii_case(&state.current_dir);
                let label = if create_new {
                    format!("创建并移动到新文件夹：{target_dir}")
                } else {
                    display_folder_label(&target_dir)
                };
                let rel = source_rel.clone();
                let busy = state.busy;
                let row_icon = if create_new {
                    WeftleafIcon::FolderPlus
                } else {
                    WeftleafIcon::Folder
                };

                list = list.child(HoverFill::new(
                    ("move-folder-row-fill", idx),
                    div()
                        .id(("move-folder-row", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .when(!busy, |el| el.cursor_pointer())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if !busy {
                                view.execute_move_document(
                                    rel.clone(),
                                    target_dir.clone(),
                                    create_new,
                                    window,
                                    cx,
                                );
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .text_color(if create_new { p.accent } else { p.icon })
                                        .child(sized_icon(row_icon, 15.0)),
                                )
                                .child(
                                    div()
                                        .text_size(ui_rem(13.0))
                                        .font_weight(if create_new || idx == selected_idx {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if create_new {
                                            p.accent
                                        } else {
                                            p.text_primary
                                        })
                                        .child(label),
                                ),
                        )
                        .when(is_current, |el| {
                            el.child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child("当前位置"),
                            )
                        }),
                    if idx == selected_idx {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        let opt_count = options.len();
        div()
            .id("move-document-card")
            .w(px(540.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                if view.move_modal_input.read(cx).is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta
                    && let Some(ActiveOverlay::MoveDocument(s)) = view.active_overlay.as_mut()
                {
                    s.selected = step_selection_index(s.selected, opt_count, delta);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(sized_icon(WeftleafIcon::FolderMove, 15.0))
                                    .child(
                                        div()
                                            .text_size(ui_rem(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child("将文件移动到…"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child(format!(
                                        "文件：{} · ↑↓ 选择 · Enter 移动",
                                        state.relative_path
                                    )),
                            ),
                    )
                    .child(
                        Button::new("move-doc-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.move_modal_input))
            .child(list)
            .when_some(state.error.as_deref(), |el, msg| {
                el.child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.status_err)
                        .child(msg.to_string()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("move-doc-cancel")
                            .ghost()
                            .compact()
                            .label("取消")
                            .disabled(state.busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    )
                    .child(
                        Button::new("move-doc-confirm")
                            .primary()
                            .compact()
                            .label(if state.busy {
                                "移动中…"
                            } else {
                                "移动到此处"
                            })
                            .disabled(state.busy || state.loading || options.is_empty())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.confirm_move_document_selected(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_merge_note_card(
        &self,
        state: &MergeNoteModalState,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let selected_idx = state.selected.min(state.candidates.len().saturating_sub(1));
        let source_rel = state.source_relative_path.clone();
        let delete_source = state.delete_source;
        let busy = state.busy;

        let mut list = div()
            .id("merge-target-list")
            .flex()
            .flex_col()
            .max_h(px(300.0))
            .gap(px(3.0))
            .overflow_y_scroll();

        if state.loading {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("正在检索可合并的目标笔记…"),
            );
        } else if state.candidates.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("未找到其他可合并的 Markdown 笔记"),
            );
        } else {
            for (idx, item) in state.candidates.iter().enumerate() {
                let target_rel = item.relative_path.clone();
                let src = source_rel.clone();
                list = list.child(HoverFill::new(
                    ("merge-note-row-fill", idx),
                    div()
                        .id(("merge-note-row", idx))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .when(!busy, |el| el.cursor_pointer())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if !busy {
                                view.execute_merge_note(
                                    src.clone(),
                                    target_rel.clone(),
                                    delete_source,
                                    window,
                                    cx,
                                );
                            }
                        }))
                        .child(
                            div()
                                .text_size(ui_rem(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(item.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.0))
                                .text_color(p.text_secondary)
                                .child(item.relative_path.clone()),
                        ),
                    if idx == selected_idx {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        let cand_count = state.candidates.len();
        let source_name = display_note_name(
            state
                .source_relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&state.source_relative_path),
        );

        div()
            .id("merge-note-card")
            .w(px(560.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                if view.merge_modal_input.read(cx).is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => Some(-1),
                    "down" => Some(1),
                    _ => None,
                };
                if let Some(delta) = delta
                    && let Some(ActiveOverlay::MergeNote(s)) = view.active_overlay.as_mut()
                {
                    s.selected = step_selection_index(s.selected, cand_count, delta);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(sized_icon(WeftleafIcon::GitMerge, 15.0))
                                    .child(
                                        div()
                                            .text_size(ui_rem(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child(format!("将〈{source_name}〉合并到…")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child(
                                        "会将源笔记正文追加到目标笔记末尾，并自动为目标笔记保存合并前版本快照",
                                    ),
                            ),
                    )
                    .child(
                        Button::new("merge-note-close")
                            .ghost()
                            .compact()
                            .label("Esc 关闭")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.merge_modal_input))
            .child(list)
            .child(
                div()
                    .id("merge-delete-source-toggle")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.toggle_merge_delete_source(cx);
                    }))
                    .child(
                        div()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(if delete_source { p.accent } else { p.border })
                            .bg(if delete_source {
                                p.accent
                            } else {
                                p.surface
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(delete_source, |el| {
                                el.child(
                                    div()
                                        .text_color(p.surface)
                                        .child(sized_icon(WeftleafIcon::Check, 11.0)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_primary)
                            .child("合并完成后将原笔记移至回收站"),
                    ),
            )
            .when_some(state.error.as_deref(), |el, msg| {
                el.child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.status_err)
                        .child(msg.to_string()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("merge-note-cancel")
                            .ghost()
                            .compact()
                            .label("取消")
                            .disabled(state.busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    )
                    .child(
                        Button::new("merge-note-confirm")
                            .primary()
                            .compact()
                            .label(if state.busy { "合并中…" } else { "合并到选中笔记" })
                            .disabled(state.busy || state.loading || state.candidates.is_empty())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.confirm_merge_note_selected(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_version_history_card(
        &self,
        state: &VersionHistoryModalState,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let file_name = state
            .relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&state.relative_path);
        let display_name = display_note_name(file_name);

        let mut timeline = div()
            .id("version-history-timeline")
            .w(px(250.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .pr(px(10.0))
            .border_r_1()
            .border_color(p.border_subtle)
            .overflow_y_scroll();

        if state.loading_list {
            timeline = timeline.child(
                div()
                    .p(px(10.0))
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child("正在加载版本历史…"),
            );
        } else if state.snapshots.is_empty() {
            timeline = timeline.child(
                div()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(ui_rem(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("暂无历史版本"),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(
                                "后续修改保存、合并或恢复时会自动记录修改前快照，你也可以手动创建当前版本快照。",
                            ),
                    ),
            );
        } else {
            for (idx, snap) in state.snapshots.iter().enumerate() {
                let snap_id = snap.snapshot_id;
                let is_selected = state.selected_id == Some(snap_id);
                let time_label = format_relative_time_zh(snap.created_at_ms);
                let reason_label = format_snapshot_reason(&snap.reason);
                let size_label = format_file_size(snap.size_bytes);
                let rev_short: String = snap.revision.as_str().chars().take(10).collect();

                timeline = timeline.child(HoverFill::new(
                    ("vh-snap-fill", idx),
                    div()
                        .id(("vh-snap-row", idx))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.select_version_history_snapshot(snap_id, window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(ui_rem(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(time_label),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(99.0))
                                        .bg(p.accent_soft)
                                        .text_size(ui_rem(10.5))
                                        .text_color(p.accent)
                                        .child(reason_label),
                                ),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.0))
                                .text_color(p.text_secondary)
                                .child(format!("{size_label} · {rev_short}")),
                        ),
                    if is_selected {
                        p.selected_bg
                    } else {
                        p.hover_bg.opacity(0.0)
                    },
                    p.hover_bg,
                ));
            }
        }

        let right_body = if state.loading_snapshot {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_rem(12.5))
                .text_color(p.text_secondary)
                .child("正在读取所选快照内容…")
                .into_any_element()
        } else if let Some(ref snap_text) = state.selected_content {
            match state.view_mode {
                VersionHistoryViewMode::Preview => {
                    let mut lines_box = div()
                        .id("vh-preview-scroll")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .p(px(12.0))
                        .rounded(radius::MD)
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border_subtle)
                        .overflow_y_scroll();
                    if snap_text.is_empty() {
                        lines_box = lines_box.child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_secondary)
                                .child("（此版本为空白文档）"),
                        );
                    } else {
                        for (i, line) in snap_text.lines().take(2000).enumerate() {
                            lines_box = lines_box.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .w(px(32.0))
                                            .flex_none()
                                            .text_right()
                                            .text_size(ui_rem(11.0))
                                            .text_color(p.text_secondary)
                                            .child(format!("{}", i + 1)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(ui_rem(12.5))
                                            .text_color(p.text_primary)
                                            .child(if line.is_empty() {
                                                " ".to_string()
                                            } else {
                                                line.to_string()
                                            }),
                                    ),
                            );
                        }
                    }
                    lines_box.into_any_element()
                }
                VersionHistoryViewMode::Diff => {
                    let (diff_lines, truncated) =
                        compute_line_diff(snap_text, &state.current_content);
                    let has_changes = diff_lines.iter().any(|l| l.kind != DiffLineKind::Context);
                    let mut diff_box = div()
                        .id("vh-diff-scroll")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .p(px(10.0))
                        .rounded(radius::MD)
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border_subtle)
                        .overflow_y_scroll();
                    if !has_changes {
                        diff_box = diff_box.child(
                            div()
                                .p(px(8.0))
                                .text_size(ui_rem(12.5))
                                .text_color(p.text_secondary)
                                .child("此快照与当前文档内容完全一致，无差异。"),
                        );
                    } else {
                        for line in diff_lines {
                            let (prefix, bg, fg) = match line.kind {
                                DiffLineKind::Added => {
                                    ("+", p.status_ok.opacity(0.14), p.status_ok)
                                }
                                DiffLineKind::Removed => ("-", p.status_err_bg, p.status_err),
                                DiffLineKind::Context => {
                                    (" ", p.canvas.opacity(0.0), p.text_primary)
                                }
                            };
                            diff_box = diff_box.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(bg)
                                    .child(
                                        div()
                                            .w(px(14.0))
                                            .flex_none()
                                            .text_size(ui_rem(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(prefix),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(ui_rem(12.0))
                                            .text_color(fg)
                                            .child(if line.text.is_empty() {
                                                " ".to_string()
                                            } else {
                                                line.text
                                            }),
                                    ),
                            );
                        }
                        if truncated {
                            diff_box = diff_box.child(
                                div()
                                    .pt(px(6.0))
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child("（差异行数较多，仅展示前 1500 行）"),
                            );
                        }
                    }
                    diff_box.into_any_element()
                }
            }
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::MD)
                .bg(p.canvas)
                .border_1()
                .border_color(p.border_subtle)
                .text_size(ui_rem(12.5))
                .text_color(p.text_secondary)
                .child("从左侧选择一个历史版本以查看内容或对比差异")
                .into_any_element()
        };

        let copy_content = state.selected_content.clone();
        let can_restore = state.selected_id.is_some()
            && state.selected_content.is_some()
            && !state.busy
            && !state.read_only;

        div()
            .id("version-history-card")
            .w(px(860.0))
            .h(px(580.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(16.0))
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
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(sized_icon(WeftleafIcon::History, 16.0))
                                    .child(
                                        div()
                                            .text_size(ui_rem(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child(format!("版本历史 · {display_name}")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child(format!(
                                        "{} · 共 {} 个本地快照（最多保留 50 个）",
                                        state.relative_path,
                                        state.snapshots.len()
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("vh-create-snapshot")
                                    .compact()
                                    .icon(sized_icon(WeftleafIcon::Plus, 13.0))
                                    .label("创建当前快照")
                                    .disabled(state.busy)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.create_manual_version_snapshot(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("vh-close")
                                    .ghost()
                                    .compact()
                                    .label("Esc 关闭")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_active_overlay(window, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(state.notice.as_deref(), |el, msg| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(radius::SM)
                        .bg(p.accent_soft)
                        .text_size(ui_rem(12.0))
                        .text_color(p.accent)
                        .child(msg.to_string()),
                )
            })
            .when_some(state.error.as_deref(), |el, msg| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(radius::SM)
                        .bg(p.status_err_bg)
                        .text_size(ui_rem(12.0))
                        .text_color(p.status_err)
                        .child(msg.to_string()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(timeline)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        Segmented::new("vh-view-mode", p)
                                            .compact()
                                            .selected(Some(match state.view_mode {
                                                VersionHistoryViewMode::Preview => 0,
                                                VersionHistoryViewMode::Diff => 1,
                                            }))
                                            .item(
                                                "内容预览",
                                                cx.listener(|view, _, _, cx| {
                                                    view.set_version_history_view_mode(
                                                        VersionHistoryViewMode::Preview,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .item(
                                                "对比当前差异",
                                                cx.listener(|view, _, _, cx| {
                                                    view.set_version_history_view_mode(
                                                        VersionHistoryViewMode::Diff,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                Button::new("vh-copy-snap")
                                                    .ghost()
                                                    .compact()
                                                    .icon(sized_icon(WeftleafIcon::Copy, 13.0))
                                                    .label("复制此版本")
                                                    .disabled(copy_content.is_none())
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            if let Some(text) = copy_content.clone()
                                                            {
                                                                view.copy_text_with_notice(
                                                                    text,
                                                                    "已复制所选历史版本内容",
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("vh-restore-snap")
                                                    .primary()
                                                    .compact()
                                                    .icon(sized_icon(WeftleafIcon::RotateCcw, 13.0))
                                                    .label(if state.busy {
                                                        "恢复中…"
                                                    } else {
                                                        "恢复此版本"
                                                    })
                                                    .disabled(!can_restore)
                                                    .on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            view.restore_selected_version_snapshot(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    ),
                            )
                            .child(right_body),
                    ),
            )
            .into_any_element()
    }

    fn render_add_property_card(
        &self,
        state: &AddPropertyModalState,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let note_name = display_note_name(
            state
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&state.relative_path),
        );
        let key_raw = self.property_key_input.read(cx).value().to_string();
        let val_raw = self.property_value_input.read(cx).value().to_string();
        let doc_text = self.editor.current_text(cx);
        let existing = find_existing_frontmatter_property(&doc_text, &key_raw);
        let existing_is_list = matches!(
            existing.as_ref().map(|e| e.shape),
            Some(ExistingPropertyShape::BlockList | ExistingPropertyShape::InlineList)
        );

        let key_trimmed = key_raw.trim();
        let preview_yaml = if !key_trimmed.is_empty() && validate_property_key(key_trimmed).is_ok()
        {
            let preview_key = existing
                .as_ref()
                .map(|e| e.key.as_str())
                .unwrap_or(key_trimmed);
            let val = build_note_property_value(
                preview_key,
                state.value_kind,
                &val_raw,
                state.bool_value,
            );
            Some(
                format_property_yaml_preview(preview_key, &val)
                    .trim_end()
                    .to_string(),
            )
        } else {
            None
        };

        let value_placeholder = match state.value_kind {
            PropertyValueKind::Text => "输入文本值（留空将写入空字符串 \"\"）…",
            PropertyValueKind::List => "输入多个值，使用逗号分隔（如 Rust, GPUI, 笔记）…",
            PropertyValueKind::Boolean => "",
            PropertyValueKind::Number => "输入数字（如 10 或 3.14）…",
        };
        let value_label = match state.value_kind {
            PropertyValueKind::Text => "属性值（文本）",
            PropertyValueKind::List => "属性值（列表项，逗号分隔）",
            PropertyValueKind::Boolean => "属性值（布尔）",
            PropertyValueKind::Number => "属性值（数字）",
        };
        let mono_font = resolve_mono_font(&self.user_config, cx);

        let mut presets_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (idx, preset) in PROPERTY_PRESETS.iter().copied().enumerate() {
            let active = key_trimmed.eq_ignore_ascii_case(preset.key);
            presets_row = presets_row.child(
                div()
                    .id(("add-prop-preset", idx))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if active { p.accent } else { p.border_subtle })
                    .bg(if active { p.selected_bg } else { p.panel_bg })
                    .text_size(ui_rem(11.5))
                    .text_color(if active { p.accent } else { p.text_secondary })
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover_bg))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.apply_property_preset(preset, window, cx);
                    }))
                    .child(preset.label),
            );
        }

        let existing_notice = existing.as_ref().map(|ex| {
            let detail = match ex.shape {
                ExistingPropertyShape::BlockList | ExistingPropertyShape::InlineList => {
                    if state.value_kind == PropertyValueKind::List && state.append_to_existing_list
                    {
                        format!(
                            "该笔记已存在列表属性 `{}`（当前 {} 项），将自动去重追加新项。",
                            ex.key,
                            ex.existing_items.len()
                        )
                    } else {
                        format!(
                            "该笔记已存在列表属性 `{}`（当前 {} 项），确认后将替换原值。",
                            ex.key,
                            ex.existing_items.len()
                        )
                    }
                }
                ExistingPropertyShape::Nested => {
                    format!("该笔记已存在嵌套属性 `{}`，确认后将替换为新值。", ex.key)
                }
                ExistingPropertyShape::Scalar | ExistingPropertyShape::Empty => {
                    format!("该笔记已存在属性 `{}`，确认后将更新其值。", ex.key)
                }
            };
            let show_append_toggle =
                existing_is_list && state.value_kind == PropertyValueKind::List;
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(radius::SM)
                .bg(p.selected_bg.opacity(0.65))
                .border_1()
                .border_color(p.border_subtle)
                .child(
                    div()
                        .text_size(ui_rem(11.5))
                        .text_color(p.text_primary)
                        .child(detail),
                )
                .when(show_append_toggle, |el| {
                    el.child(
                        Segmented::new("add-prop-list-mode", p)
                            .compact()
                            .selected(Some(if state.append_to_existing_list { 0 } else { 1 }))
                            .item(
                                "追加到列表",
                                cx.listener(|view, _, _, cx| {
                                    view.set_add_property_append_mode(true, cx);
                                }),
                            )
                            .item(
                                "覆盖原列表",
                                cx.listener(|view, _, _, cx| {
                                    view.set_add_property_append_mode(false, cx);
                                }),
                            ),
                    )
                })
        });

        let kind_idx = PropertyValueKind::ALL
            .iter()
            .position(|k| *k == state.value_kind)
            .unwrap_or(0);
        let mut kind_segmented = Segmented::new("add-prop-kind", p)
            .compact()
            .selected(Some(kind_idx));
        for kind in PropertyValueKind::ALL.iter().copied() {
            kind_segmented = kind_segmented.item(
                kind.label(),
                cx.listener(move |view, _, window, cx| {
                    view.set_add_property_kind(kind, window, cx);
                }),
            );
        }

        let confirm_label = if existing.is_some() {
            "更新属性"
        } else {
            "添加属性"
        };

        div()
            .id("add-property-card")
            .w(px(520.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(18.0))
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
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(sized_icon(WeftleafIcon::CirclePlus, 16.0).text_color(p.accent))
                                    .child(
                                        div()
                                            .text_size(ui_rem(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child("增加笔记属性"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.text_secondary)
                                    .child(format!(
                                        "为「{note_name}」写入 YAML frontmatter，无损保留原有属性与正文"
                                    )),
                            ),
                    )
                    .child(
                        Button::new("add-prop-close")
                            .ghost()
                            .compact()
                            .label("Esc")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("常用属性"),
                    )
                    .child(presets_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("属性名"),
                    )
                    .child(Input::new(&self.property_key_input).cleanable(true)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("值类型"),
                    )
                    .child(kind_segmented),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(value_label),
                    )
                    .child(if state.value_kind == PropertyValueKind::Boolean {
                        Segmented::new("add-prop-bool", p)
                            .compact()
                            .selected(Some(if state.bool_value { 0 } else { 1 }))
                            .item(
                                "true（是）",
                                cx.listener(|view, _, _, cx| {
                                    view.set_add_property_bool(true, cx);
                                }),
                            )
                            .item(
                                "false（否）",
                                cx.listener(|view, _, _, cx| {
                                    view.set_add_property_bool(false, cx);
                                }),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(Input::new(&self.property_value_input).cleanable(true))
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(value_placeholder),
                            )
                            .into_any_element()
                    }),
            )
            .when_some(existing_notice, |el, notice| el.child(notice))
            .when_some(preview_yaml, |el, yaml| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .bg(p.panel_bg)
                        .border_1()
                        .border_color(p.border_subtle)
                        .child(
                            div()
                                .text_size(ui_rem(11.0))
                                .text_color(p.text_secondary)
                                .child("YAML 写入预览"),
                        )
                        .child(
                            div()
                                .font_family(mono_font)
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_primary)
                                .child(yaml),
                        ),
                )
            })
            .when_some(state.error.as_ref(), |el, err| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(radius::SM)
                        .bg(p.status_err.opacity(0.12))
                        .text_size(ui_rem(12.0))
                        .text_color(p.status_err)
                        .child(err.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pt(px(2.0))
                    .child(
                        div()
                            .text_size(ui_rem(11.0))
                            .text_color(p.text_secondary)
                            .child("支持 Ctrl+Z 撤销"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(
                                Button::new("add-prop-cancel")
                                    .ghost()
                                    .compact()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_active_overlay(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("add-prop-confirm")
                                    .primary()
                                    .compact()
                                    .label(confirm_label)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.confirm_add_property_dialog(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_confirm_delete_card(
        &self,
        relative_path: &str,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == weftleaf_core::VaultKind::Memory);
        let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
        let display_name = crate::views::display_note_name(file_name);
        let target_note = if is_memory_vault {
            "记忆条目将移至记忆回收站，可在侧栏「回收站」中恢复。"
        } else if cfg!(windows) {
            "文件将移至系统回收站，可在回收站中恢复。"
        } else {
            "删除后将从本地磁盘移除该文件，并关闭对应的已打开标签页。"
        };
        let confirm_label = if is_memory_vault || cfg!(windows) {
            "移至回收站"
        } else {
            "确认删除"
        };

        div()
            .id("confirm-delete-document-card")
            .w(px(460.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(18.0))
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
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(ui_rem(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(format!("确认删除「{display_name}」？")),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child(target_note),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(11.5))
                            .text_color(p.text_secondary)
                            .child(format!("路径：{relative_path}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("delete-doc-cancel")
                            .ghost()
                            .compact()
                            .label("取消")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_active_overlay(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("delete-doc-confirm-btn")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(radius::SM)
                            .bg(p.status_err)
                            .text_color(gpui_kit::rgb(0xffffff))
                            .text_size(ui_rem(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.confirm_delete_document(window, cx);
                            }))
                            .child(confirm_label),
                    ),
            )
            .into_any_element()
    }

    fn render_image_lightbox_overlay(
        &self,
        lightbox: &ImageLightboxState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let p = self.palette;
        let viewport = window.viewport_size();
        let vw = f32::from(viewport.width);
        let vh = f32::from(viewport.height);
        let (avail_w, avail_h) = lightbox_available_stage(vw, vh);
        let img_id = lightbox.image.id();
        let scrim_alpha = 0.84_f32;

        let mut picture = img(ImageSource::Image(Arc::clone(&lightbox.image)))
            .id(("weftleaf-lightbox-img", img_id))
            .object_fit(ObjectFit::Contain)
            .with_fallback(move || {
                div()
                    .px(px(18.0))
                    .py(px(14.0))
                    .rounded(radius::MD)
                    .bg(gpui_kit::hsla(0.0, 0.0, 0.14, 0.96))
                    .text_size(ui_rem(13.0))
                    .text_color(gpui_kit::hsla(0.0, 0.0, 1.0, 0.85))
                    .child("图片解码失败")
                    .into_any_element()
            });

        let mut image_box = div()
            .id("weftleaf-lightbox-image-box")
            .flex_none()
            .rounded(radius::SM)
            .overflow_hidden()
            .shadow(elevation::floating(&p))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation());

        match lightbox.dimensions {
            Some(dims) if dims.width > 0 && dims.height > 0 => {
                let (display_w, display_h) = lightbox_image_bounds(dims, vw, vh);
                image_box = image_box.w(px(display_w)).h(px(display_h));
                picture = picture.size_full();
            }
            _ => {
                image_box = image_box.max_w(px(avail_w)).max_h(px(avail_h));
                picture = picture.max_w(px(avail_w)).max_h(px(avail_h));
            }
        }

        let header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(LIGHTBOX_HEADER_HEIGHT))
            .px(px(12.0))
            .child(div().flex_none().w(px(36.0)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(12.0))
                    .child(
                        div()
                            .max_w(px((vw - 120.0).max(160.0)))
                            .truncate()
                            .text_size(ui_rem(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(gpui_kit::hsla(0.0, 0.0, 1.0, 0.92))
                            .child(lightbox.title.clone()),
                    ),
            )
            .child(
                div()
                    .id("weftleaf-lightbox-close-btn")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(32.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_color(gpui_kit::hsla(0.0, 0.0, 1.0, 0.78))
                    .hover(|s| {
                        s.bg(gpui_kit::hsla(0.0, 0.0, 1.0, 0.14))
                            .text_color(gpui_kit::hsla(0.0, 0.0, 1.0, 0.98))
                    })
                    .tooltip(|window, cx| Tooltip::new("关闭预览 (Esc)").build(window, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_active_overlay(window, cx);
                    }))
                    .child(sized_icon(WeftleafIcon::Close, 18.0)),
            );

        div()
            .id("weftleaf-overlay-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _, window, cx| {
                view.close_active_overlay(window, cx);
            }))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(gpui_kit::hsla(0.0, 0.0, 0.0, scrim_alpha))
                    .with_animation(
                        (
                            gpui_kit::ElementId::from("overlay-enter-image-lightbox"),
                            "scrim",
                        ),
                        motion::enter(),
                        move |el, t| el.bg(gpui_kit::hsla(0.0, 0.0, 0.0, scrim_alpha * t)),
                    ),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .px(px(LIGHTBOX_HORIZONTAL_MARGIN * 0.5))
                            .pt(px(8.0))
                            .pb(px(LIGHTBOX_VERTICAL_MARGIN - 8.0))
                            .child(image_box.child(picture)),
                    )
                    .with_animation(
                        (
                            gpui_kit::ElementId::from("overlay-enter-image-lightbox"),
                            "content",
                        ),
                        motion::enter(),
                        move |el, t| el.opacity(t).top(px(8.0 * (1.0 - t))),
                    ),
            )
            .into_any_element()
    }
}

fn lightbox_available_stage(viewport_w: f32, viewport_h: f32) -> (f32, f32) {
    let avail_w = (viewport_w - LIGHTBOX_HORIZONTAL_MARGIN).max(160.0);
    let avail_h = (viewport_h - LIGHTBOX_HEADER_HEIGHT - LIGHTBOX_VERTICAL_MARGIN).max(120.0);
    (avail_w, avail_h)
}

/// Computes the rendered `(width, height)` for an image inside the full-window lightbox so it
/// enlarges comfortably within the viewport margins, preserves aspect ratio, and avoids over-scaling
/// tiny icons.
pub(crate) fn lightbox_image_bounds(
    dims: ImageDimensions,
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    let (avail_w, avail_h) = lightbox_available_stage(viewport_w, viewport_h);
    let nat_w = dims.width.max(1) as f32;
    let nat_h = dims.height.max(1) as f32;
    let fit_scale = (avail_w / nat_w).min(avail_h / nat_h);
    let scale = fit_scale.clamp(0.05, LIGHTBOX_MAX_UPSCALE);
    let display_w = (nat_w * scale).clamp(1.0, avail_w);
    let display_h = (nat_h * scale).clamp(1.0, avail_h);
    (display_w, display_h)
}

/// Steps a keyboard selection index within `0..len`, wrapping around the ends.
pub(crate) fn step_selection_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let clamped = current.min(len - 1) as isize;
    let len_i = len as isize;
    (clamped + delta).rem_euclid(len_i) as usize
}

/// Returns `true` when pressing Enter in Global Search should open the currently
/// highlighted hit instead of re-running the search query.
pub(crate) fn should_open_selected_search_hit(
    current_query: &str,
    current_tag_filter: Option<&str>,
    last_query: &str,
    last_tag_filter: Option<&str>,
    loading: bool,
    has_hits: bool,
) -> bool {
    !loading && has_hits && current_query == last_query && current_tag_filter == last_tag_filter
}

/// Renders original-text search snippet with verified UTF-8 byte highlight spans (spec section 12.2).
fn render_highlighted_snippet(
    snippet: &str,
    highlights: &[(usize, usize)],
    p: WeftleafPalette,
) -> gpui_kit::AnyElement {
    let clean = snippet.replace('\n', " ");
    if highlights.is_empty() {
        return div()
            .text_size(ui_rem(12.0))
            .text_color(p.text_primary)
            .child(clean)
            .into_any_element();
    }

    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .text_size(ui_rem(12.0))
        .text_color(p.text_primary);
    let mut cursor = 0usize;
    for &(s, e) in highlights {
        let s = s.min(clean.len());
        let e = e.min(clean.len()).max(s);
        if !clean.is_char_boundary(s) || !clean.is_char_boundary(e) || s < cursor {
            continue;
        }
        if s > cursor {
            row = row.child(clean[cursor..s].to_string());
        }
        if e > s {
            row = row.child(
                div()
                    .px(px(2.0))
                    .rounded(radius::XS)
                    .bg(p.accent_soft)
                    .text_color(p.accent)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(clean[s..e].to_string()),
            );
        }
        cursor = e;
    }
    if cursor < clean.len() {
        row = row.child(clean[cursor..].to_string());
    }
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_selection_index_wraps_and_handles_empty() {
        assert_eq!(step_selection_index(0, 0, 1), 0);
        assert_eq!(step_selection_index(0, 0, -1), 0);
        assert_eq!(step_selection_index(0, 3, 1), 1);
        assert_eq!(step_selection_index(2, 3, 1), 0);
        assert_eq!(step_selection_index(0, 3, -1), 2);
        assert_eq!(step_selection_index(99, 3, -1), 1);
    }

    #[test]
    fn should_open_selected_search_hit_requires_fresh_non_empty_results() {
        assert!(should_open_selected_search_hit(
            "rust", None, "rust", None, false, true
        ));
        assert!(!should_open_selected_search_hit(
            "rust", None, "rus", None, false, true
        ));
        assert!(!should_open_selected_search_hit(
            "rust",
            Some("dev"),
            "rust",
            None,
            false,
            true
        ));
        assert!(!should_open_selected_search_hit(
            "rust", None, "rust", None, true, true
        ));
        assert!(!should_open_selected_search_hit(
            "rust", None, "rust", None, false, false
        ));
    }

    #[test]
    fn command_palette_finds_quick_open_by_ctrl_k_and_search() {
        let by_k = filter_palette_commands("ctrl+k");
        assert!(by_k.iter().any(|c| c.id == PaletteCommandId::QuickOpen));
        let by_search = filter_palette_commands("搜索");
        assert!(
            by_search
                .iter()
                .any(|c| c.id == PaletteCommandId::QuickOpen)
        );
        assert!(
            by_search
                .iter()
                .any(|c| c.id == PaletteCommandId::GlobalSearch)
        );
        let by_quit = filter_palette_commands("完全退出");
        assert!(by_quit.iter().any(|c| c.id == PaletteCommandId::QuitAll));
        let by_quit_en = filter_palette_commands("quit");
        assert!(by_quit_en.iter().any(|c| c.id == PaletteCommandId::QuitAll));
    }

    #[test]
    fn lightbox_image_bounds_fit_large_images_and_cap_small_icons() {
        let (w, h) = lightbox_image_bounds(
            ImageDimensions {
                width: 2400,
                height: 1200,
            },
            1440.0,
            900.0,
        );
        assert!((w - 1360.0).abs() < 0.5, "width={w}");
        assert!((h - 680.0).abs() < 0.5, "height={h}");

        let (tw, th) = lightbox_image_bounds(
            ImageDimensions {
                width: 900,
                height: 2700,
            },
            1440.0,
            900.0,
        );
        assert!((th - 816.0).abs() < 0.5, "height={th}");
        assert!((tw - 272.0).abs() < 0.5, "width={tw}");

        // Medium image enlarges up to fit without exceeding 2x natural size.
        let (mw, mh) = lightbox_image_bounds(
            ImageDimensions {
                width: 800,
                height: 450,
            },
            1440.0,
            900.0,
        );
        assert!((mw - 1360.0).abs() < 0.5, "width={mw}");
        assert!((mh - 765.0).abs() < 0.5, "height={mh}");

        // Tiny icon is capped at 2x rather than exploding to viewport width.
        let (iw, ih) = lightbox_image_bounds(
            ImageDimensions {
                width: 48,
                height: 48,
            },
            1440.0,
            900.0,
        );
        assert!((iw - 96.0).abs() < 0.5, "width={iw}");
        assert!((ih - 96.0).abs() < 0.5, "height={ih}");
    }
}
