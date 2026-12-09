use std::collections::HashMap;

use gpui_kit::component::input::Redo;
use gpui_kit::{Action, App, Global, KeyBinding, Keystroke, actions};
use weftleaf_core::{
    ShortcutSettings, canonicalize_keystroke, format_keystroke_compact, format_keystroke_display,
};

actions!(
    weftleaf,
    [
        // Existing core actions
        SaveDocument,
        NewDocument,
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        OpenVaultDialog,
        ToggleSidebar,
        QuickOpen,
        OpenQuickCapture,
        GlobalSearch,
        CommandPalette,
        TogglePreviewMode,
        ToggleInspector,
        ToggleGraph,
        NavigateBack,
        NavigateForward,
        OpenSettings,
        CloseOverlay,
        // Notes & Files (default unassigned)
        NewCanvas,
        AddNoteProperty,
        ExportPdf,
        DuplicateActiveNote,
        ReloadActiveTab,
        RevealInSidebar,
        RevealInExplorer,
        OpenWithSystem,
        CopyRelativePath,
        CopyWikilink,
        RefreshFileTree,
        // Tabs (default unassigned)
        CloseOtherTabs,
        CloseTabsToRight,
        CloseAllTabs,
        TogglePinTab,
        DuplicateTab,
        SwitchFirstTab,
        SwitchLastTab,
        // View & Layout (default unassigned)
        ModeReading,
        ModeSource,
        ModePreview,
        SplitRight,
        SplitDown,
        OpenInNewWindow,
        FocusNextPane,
        CloseSplitPane,
        ToggleMermaidMode,
        ToggleOutlineSearch,
        LocateActiveHeading,
        FocusSidebarFilter,
        SidebarTabFiles,
        SidebarTabFavorites,
        InspectorTabOutline,
        InspectorTabBacklinks,
        InspectorTabOutgoingLinks,
        InspectorTabTags,
        InspectorTabProperties,
        ToggleLineNumbers,
        ToggleSoftWrap,
        // Editor Markdown formatting (default unassigned)
        InsertBold,
        InsertItalic,
        InsertStrikethrough,
        InsertInlineCode,
        InsertCodeBlock,
        InsertWikilink,
        InsertLink,
        InsertHeading1,
        InsertHeading2,
        InsertHeading3,
        InsertBulletList,
        InsertOrderedList,
        InsertTaskItem,
        InsertBlockquote,
        InsertHorizontalRule,
        // Appearance & Zoom (default unassigned)
        CycleTheme,
        ThemeLight,
        ThemeDark,
        ThemeSystem,
        IncreaseFontSize,
        DecreaseFontSize,
        ResetFontSize,
        ZoomInUi,
        ZoomOutUi,
        ZoomResetUi,
        // Vault, AI Memory & System (default unassigned)
        ManageVaults,
        ToggleVaultSwitcher,
        SwitchDomainNotes,
        SwitchDomainMemory,
        OpenAiMemoryBindings,
        OpenCloudSyncSettings,
        TriggerCloudSync,
        OpenBackupSettings,
        CreateBackupNow,
        OpenShortcutsSettings,
        TriggerIndexScan,
        RebuildIndex,
        RefreshDaemon,
        CheckForUpdates,
        QuitAll
    ]
);

/// Grouping categories for the customizable shortcuts catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutCategory {
    Navigation,
    NotesAndFiles,
    Tabs,
    ViewAndLayout,
    EditorFormatting,
    AppearanceAndZoom,
    VaultAndSystem,
}

impl ShortcutCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Navigation => "全局与导航",
            Self::NotesAndFiles => "笔记与文件",
            Self::Tabs => "标签页",
            Self::ViewAndLayout => "视图与布局",
            Self::EditorFormatting => "编辑与格式",
            Self::AppearanceAndZoom => "外观与缩放",
            Self::VaultAndSystem => "笔记库与系统",
        }
    }
}

/// Static definition of one user-customizable shortcut command.
pub struct ShortcutCommandMeta {
    pub id: &'static str,
    pub category: ShortcutCategory,
    pub label: &'static str,
    pub keywords: &'static str,
    pub default_bindings: &'static [&'static str],
    pub make_action: fn() -> Box<dyn Action>,
}

macro_rules! shortcut_cmd {
    ($id:literal, $cat:ident, $label:literal, $keywords:literal, $defaults:expr, $action:ident) => {
        ShortcutCommandMeta {
            id: $id,
            category: ShortcutCategory::$cat,
            label: $label,
            keywords: $keywords,
            default_bindings: $defaults,
            make_action: || Box::new($action),
        }
    };
}

/// Complete catalog of configurable Weftleaf keyboard commands.
///
/// The original S1/S2 bindings retain their defaults; all newly added commands default to
/// unassigned (`&[]`) so users can opt in and bind whichever shortcuts they prefer.
pub const SHORTCUT_COMMANDS: &[ShortcutCommandMeta] = &[
    // ── 全局与导航 ──────────────────────────────────────────────────────────
    shortcut_cmd!(
        "quick_open",
        Navigation,
        "快速打开笔记或标题",
        "quick open file note jump search 快速打开 跳转 搜索",
        &["ctrl-p", "ctrl-k"],
        QuickOpen
    ),
    shortcut_cmd!(
        "quick_capture",
        Navigation,
        "打开离线闪念收件箱",
        "quick capture inbox fleeting thought note 闪念 收件箱 速记 灵感",
        &["ctrl-shift-n"],
        OpenQuickCapture
    ),
    shortcut_cmd!(
        "global_search",
        Navigation,
        "全库全文搜索",
        "search find fts 全库 搜索 检索",
        &["ctrl-shift-f"],
        GlobalSearch
    ),
    shortcut_cmd!(
        "command_palette",
        Navigation,
        "打开命令面板",
        "command palette actions 命令面板",
        &["ctrl-shift-p"],
        CommandPalette
    ),
    shortcut_cmd!(
        "open_settings",
        Navigation,
        "打开 / 关闭设置面板",
        "settings preferences config options 设置 偏好 配置",
        &["ctrl-,"],
        OpenSettings
    ),
    shortcut_cmd!(
        "navigate_back",
        Navigation,
        "导航历史后退",
        "back history previous navigate 后退 历史",
        &["alt-left"],
        NavigateBack
    ),
    shortcut_cmd!(
        "navigate_forward",
        Navigation,
        "导航历史前进",
        "forward history next navigate 前进 历史",
        &["alt-right"],
        NavigateForward
    ),
    shortcut_cmd!(
        "focus_sidebar_filter",
        Navigation,
        "聚焦侧栏文件筛选框",
        "sidebar filter search files tree 侧栏 筛选 文件树",
        &[],
        FocusSidebarFilter
    ),
    shortcut_cmd!(
        "toggle_outline_search",
        Navigation,
        "打开 / 关闭大纲标题筛选",
        "outline search heading toc 大纲 标题 筛选",
        &[],
        ToggleOutlineSearch
    ),
    shortcut_cmd!(
        "locate_active_heading",
        Navigation,
        "在大纲中定位当前标题",
        "outline locate current heading 大纲 定位 当前标题",
        &[],
        LocateActiveHeading
    ),
    // ── 笔记与文件 ──────────────────────────────────────────────────────────
    shortcut_cmd!(
        "new_document",
        NotesAndFiles,
        "新建 Markdown 笔记",
        "new note create markdown 新建 笔记",
        &["ctrl-n"],
        NewDocument
    ),
    shortcut_cmd!(
        "save_document",
        NotesAndFiles,
        "保存当前笔记",
        "save write file 保存",
        &["ctrl-s"],
        SaveDocument
    ),
    shortcut_cmd!(
        "open_vault",
        NotesAndFiles,
        "打开 / 切换笔记目录",
        "open vault folder directory 打开 目录 笔记库",
        &["ctrl-o"],
        OpenVaultDialog
    ),
    shortcut_cmd!(
        "new_canvas",
        NotesAndFiles,
        "新建空白白板 (.canvas)",
        "new canvas whiteboard board 新建 白板 画布",
        &[],
        NewCanvas
    ),
    shortcut_cmd!(
        "add_note_property",
        NotesAndFiles,
        "增加笔记属性 (YAML Frontmatter)",
        "property frontmatter metadata yaml tags aliases 属性 元数据 增加 添加",
        &[],
        AddNoteProperty
    ),
    shortcut_cmd!(
        "export_pdf",
        NotesAndFiles,
        "导出当前笔记为 PDF",
        "export pdf print document save 导出 打印 文档",
        &[],
        ExportPdf
    ),
    shortcut_cmd!(
        "duplicate_active_note",
        NotesAndFiles,
        "复制当前笔记副本",
        "duplicate copy note file 复制 副本",
        &[],
        DuplicateActiveNote
    ),
    shortcut_cmd!(
        "reload_active_tab",
        NotesAndFiles,
        "从磁盘重新加载当前文件",
        "reload refresh disk file 重新加载 刷新",
        &[],
        ReloadActiveTab
    ),
    shortcut_cmd!(
        "reveal_in_sidebar",
        NotesAndFiles,
        "在文件树中定位当前文件",
        "reveal sidebar file tree locate 定位 文件树 侧栏",
        &[],
        RevealInSidebar
    ),
    shortcut_cmd!(
        "reveal_in_explorer",
        NotesAndFiles,
        "在资源管理器中显示当前文件",
        "explorer folder os reveal show 资源管理器 文件夹 显示",
        &[],
        RevealInExplorer
    ),
    shortcut_cmd!(
        "open_with_system",
        NotesAndFiles,
        "使用系统默认程序打开当前文件",
        "open external system default app 系统 默认程序 打开",
        &[],
        OpenWithSystem
    ),
    shortcut_cmd!(
        "copy_relative_path",
        NotesAndFiles,
        "复制当前文件相对路径",
        "copy path relative 复制 路径",
        &[],
        CopyRelativePath
    ),
    shortcut_cmd!(
        "copy_wikilink",
        NotesAndFiles,
        "复制当前笔记双链 [[...]]",
        "copy wikilink link 复制 双链 链接",
        &[],
        CopyWikilink
    ),
    shortcut_cmd!(
        "refresh_file_tree",
        NotesAndFiles,
        "刷新侧栏文件树",
        "refresh tree folder files 刷新 文件树 目录",
        &[],
        RefreshFileTree
    ),
    // ── 标签页 ──────────────────────────────────────────────────────────────
    shortcut_cmd!(
        "new_tab",
        Tabs,
        "新建空白标签页",
        "new tab empty 新建 空白 标签页",
        &["ctrl-t"],
        NewTab
    ),
    shortcut_cmd!(
        "close_tab",
        Tabs,
        "关闭当前标签页",
        "close tab 关闭 当前 标签页",
        &["ctrl-w"],
        CloseTab
    ),
    shortcut_cmd!(
        "next_tab",
        Tabs,
        "切换到下一个标签页",
        "next tab switch 下一个 标签页",
        &["ctrl-tab"],
        NextTab
    ),
    shortcut_cmd!(
        "prev_tab",
        Tabs,
        "切换到上一个标签页",
        "prev previous tab switch 上一个 标签页",
        &["ctrl-shift-tab"],
        PrevTab
    ),
    shortcut_cmd!(
        "close_other_tabs",
        Tabs,
        "关闭其他标签页",
        "close other tabs 关闭 其他 标签页",
        &[],
        CloseOtherTabs
    ),
    shortcut_cmd!(
        "close_tabs_to_right",
        Tabs,
        "关闭右侧标签页",
        "close right tabs 关闭 右侧 标签页",
        &[],
        CloseTabsToRight
    ),
    shortcut_cmd!(
        "close_all_tabs",
        Tabs,
        "关闭全部标签页",
        "close all tabs 关闭 全部 标签页",
        &[],
        CloseAllTabs
    ),
    shortcut_cmd!(
        "toggle_pin_tab",
        Tabs,
        "锁定 / 取消锁定当前标签页",
        "pin unpin lock tab 锁定 固定 标签页",
        &[],
        TogglePinTab
    ),
    shortcut_cmd!(
        "duplicate_tab",
        Tabs,
        "复制当前标签页",
        "duplicate clone tab 复制 标签页",
        &[],
        DuplicateTab
    ),
    shortcut_cmd!(
        "switch_first_tab",
        Tabs,
        "切换到第一个标签页",
        "first tab switch 第一个 标签页",
        &[],
        SwitchFirstTab
    ),
    shortcut_cmd!(
        "switch_last_tab",
        Tabs,
        "切换到最后一个标签页",
        "last tab switch 最后一个 标签页",
        &[],
        SwitchLastTab
    ),
    // ── 视图与布局 ──────────────────────────────────────────────────────────
    shortcut_cmd!(
        "toggle_sidebar",
        ViewAndLayout,
        "折叠 / 展开左侧栏",
        "sidebar left panel toggle 左侧栏 导航",
        &["ctrl-b"],
        ToggleSidebar
    ),
    shortcut_cmd!(
        "toggle_preview_mode",
        ViewAndLayout,
        "切换阅读视图 / 编辑模式",
        "toggle view mode reading preview edit 视图 阅读 实时阅览 编辑 切换",
        &["ctrl-shift-v"],
        TogglePreviewMode
    ),
    shortcut_cmd!(
        "toggle_inspector",
        ViewAndLayout,
        "折叠 / 展开右侧大纲预览栏",
        "inspector outline right panel toggle 右侧栏 大纲",
        &["ctrl-shift-o"],
        ToggleInspector
    ),
    shortcut_cmd!(
        "toggle_graph",
        ViewAndLayout,
        "打开 / 切换关系图谱",
        "graph network links 关系 图谱 网络",
        &["ctrl-g"],
        ToggleGraph
    ),
    shortcut_cmd!(
        "mode_reading",
        ViewAndLayout,
        "切换到阅读视图",
        "reading view mode readonly copy 阅读 视图 只读 复制",
        &[],
        ModeReading
    ),
    shortcut_cmd!(
        "mode_source",
        ViewAndLayout,
        "切换到源码模式",
        "source view mode raw markdown 源码 模式 视图",
        &[],
        ModeSource
    ),
    shortcut_cmd!(
        "mode_preview",
        ViewAndLayout,
        "切换到实时阅览",
        "preview live edit view mode 预览 实时阅览 编辑 视图",
        &[],
        ModePreview
    ),
    shortcut_cmd!(
        "split_right",
        ViewAndLayout,
        "左右分屏",
        "split right horizontal pane 左右 分屏 窗格",
        &[],
        SplitRight
    ),
    shortcut_cmd!(
        "split_down",
        ViewAndLayout,
        "上下分屏",
        "split down vertical pane 上下 分屏 窗格",
        &[],
        SplitDown
    ),
    shortcut_cmd!(
        "open_in_new_window",
        ViewAndLayout,
        "在新窗口中打开",
        "open new window popout 新窗口 独立 窗口",
        &[],
        OpenInNewWindow
    ),
    shortcut_cmd!(
        "focus_next_pane",
        ViewAndLayout,
        "切换到下一个分屏窗格",
        "focus next pane split 切换 分屏 窗格",
        &[],
        FocusNextPane
    ),
    shortcut_cmd!(
        "close_split_pane",
        ViewAndLayout,
        "关闭当前分屏窗格",
        "close split pane 关闭 分屏 窗格",
        &[],
        CloseSplitPane
    ),
    shortcut_cmd!(
        "toggle_mermaid_mode",
        ViewAndLayout,
        "切换 Mermaid 图表 / 源码显示",
        "mermaid diagram source chart 图表 源码 流程图",
        &[],
        ToggleMermaidMode
    ),
    shortcut_cmd!(
        "sidebar_tab_files",
        ViewAndLayout,
        "侧栏切换到文件树",
        "sidebar files tree 侧栏 文件树",
        &[],
        SidebarTabFiles
    ),
    shortcut_cmd!(
        "sidebar_tab_favorites",
        ViewAndLayout,
        "侧栏切换到收藏夹",
        "sidebar favorites bookmarks star 侧栏 收藏 书签",
        &[],
        SidebarTabFavorites
    ),
    shortcut_cmd!(
        "inspector_tab_outline",
        ViewAndLayout,
        "右侧栏切换到大纲",
        "inspector outline toc 右侧栏 大纲 目录",
        &[],
        InspectorTabOutline
    ),
    shortcut_cmd!(
        "inspector_tab_backlinks",
        ViewAndLayout,
        "右侧栏切换到反向链接",
        "inspector backlinks incoming 右侧栏 反向链接 反链",
        &[],
        InspectorTabBacklinks
    ),
    shortcut_cmd!(
        "inspector_tab_outgoing_links",
        ViewAndLayout,
        "右侧栏切换到出链",
        "inspector outgoing links 右侧栏 出链",
        &[],
        InspectorTabOutgoingLinks
    ),
    shortcut_cmd!(
        "inspector_tab_tags",
        ViewAndLayout,
        "右侧栏切换到标签",
        "inspector tags 右侧栏 标签",
        &[],
        InspectorTabTags
    ),
    shortcut_cmd!(
        "inspector_tab_properties",
        ViewAndLayout,
        "右侧栏切换到笔记属性",
        "inspector properties frontmatter metadata 右侧栏 属性 元数据",
        &[],
        InspectorTabProperties
    ),
    shortcut_cmd!(
        "toggle_line_numbers",
        ViewAndLayout,
        "切换编辑器行号显示",
        "line numbers gutter editor 行号 编辑器",
        &[],
        ToggleLineNumbers
    ),
    shortcut_cmd!(
        "toggle_soft_wrap",
        ViewAndLayout,
        "切换编辑器自动换行",
        "soft wrap word wrap editor 自动换行 折行",
        &[],
        ToggleSoftWrap
    ),
    // ── 编辑与格式 ──────────────────────────────────────────────────────────
    shortcut_cmd!(
        "insert_bold",
        EditorFormatting,
        "切换 / 插入粗体 (**文本**)",
        "bold strong markdown format 粗体 加粗",
        &[],
        InsertBold
    ),
    shortcut_cmd!(
        "insert_italic",
        EditorFormatting,
        "切换 / 插入斜体 (*文本*)",
        "italic emphasis markdown format 斜体",
        &[],
        InsertItalic
    ),
    shortcut_cmd!(
        "insert_strikethrough",
        EditorFormatting,
        "切换 / 插入删除线 (~~文本~~)",
        "strikethrough delete markdown format 删除线",
        &[],
        InsertStrikethrough
    ),
    shortcut_cmd!(
        "insert_inline_code",
        EditorFormatting,
        "切换 / 插入行内代码 (`代码`)",
        "inline code markdown format 行内代码 代码",
        &[],
        InsertInlineCode
    ),
    shortcut_cmd!(
        "insert_code_block",
        EditorFormatting,
        "插入代码块 (```)",
        "code block fence markdown 代码块",
        &[],
        InsertCodeBlock
    ),
    shortcut_cmd!(
        "insert_wikilink",
        EditorFormatting,
        "插入双链 ([[...]])",
        "wikilink internal link 双链 内部链接",
        &[],
        InsertWikilink
    ),
    shortcut_cmd!(
        "insert_link",
        EditorFormatting,
        "插入 Markdown 链接 ([文本](url))",
        "link url href markdown 链接 超链接",
        &[],
        InsertLink
    ),
    shortcut_cmd!(
        "insert_heading_1",
        EditorFormatting,
        "插入一级标题 (# )",
        "heading h1 title 一级标题 标题",
        &[],
        InsertHeading1
    ),
    shortcut_cmd!(
        "insert_heading_2",
        EditorFormatting,
        "插入二级标题 (## )",
        "heading h2 title 二级标题 标题",
        &[],
        InsertHeading2
    ),
    shortcut_cmd!(
        "insert_heading_3",
        EditorFormatting,
        "插入三级标题 (### )",
        "heading h3 title 三级标题 标题",
        &[],
        InsertHeading3
    ),
    shortcut_cmd!(
        "insert_bullet_list",
        EditorFormatting,
        "插入无序列表 (- )",
        "bullet unordered list 无序列表 列表",
        &[],
        InsertBulletList
    ),
    shortcut_cmd!(
        "insert_ordered_list",
        EditorFormatting,
        "插入有序列表 (1. )",
        "ordered numbered list 有序列表 编号列表",
        &[],
        InsertOrderedList
    ),
    shortcut_cmd!(
        "insert_task_item",
        EditorFormatting,
        "插入待办事项 (- [ ] )",
        "task todo checkbox checklist 待办 任务 复选框",
        &[],
        InsertTaskItem
    ),
    shortcut_cmd!(
        "insert_blockquote",
        EditorFormatting,
        "插入引用块 (> )",
        "quote blockquote 引用",
        &[],
        InsertBlockquote
    ),
    shortcut_cmd!(
        "insert_horizontal_rule",
        EditorFormatting,
        "插入分割线 (---)",
        "horizontal rule divider hr 分割线 横线",
        &[],
        InsertHorizontalRule
    ),
    // ── 外观与缩放 ──────────────────────────────────────────────────────────
    shortcut_cmd!(
        "cycle_theme",
        AppearanceAndZoom,
        "循环切换明暗主题",
        "theme light dark system cycle 主题 深色 浅色 切换",
        &[],
        CycleTheme
    ),
    shortcut_cmd!(
        "theme_light",
        AppearanceAndZoom,
        "切换到浅色主题",
        "theme light 浅色 亮色 主题",
        &[],
        ThemeLight
    ),
    shortcut_cmd!(
        "theme_dark",
        AppearanceAndZoom,
        "切换到深色主题",
        "theme dark 深色 暗色 主题",
        &[],
        ThemeDark
    ),
    shortcut_cmd!(
        "theme_system",
        AppearanceAndZoom,
        "主题跟随系统",
        "theme system auto 跟随系统 主题",
        &[],
        ThemeSystem
    ),
    shortcut_cmd!(
        "increase_font_size",
        AppearanceAndZoom,
        "增大编辑与预览字号",
        "font size increase larger bigger 增大 放大 字号 字体",
        &[],
        IncreaseFontSize
    ),
    shortcut_cmd!(
        "decrease_font_size",
        AppearanceAndZoom,
        "减小编辑与预览字号",
        "font size decrease smaller 减小 缩小 字号 字体",
        &[],
        DecreaseFontSize
    ),
    shortcut_cmd!(
        "reset_font_size",
        AppearanceAndZoom,
        "重置编辑与预览字号",
        "font size reset default 重置 恢复 默认 字号",
        &[],
        ResetFontSize
    ),
    shortcut_cmd!(
        "zoom_in_ui",
        AppearanceAndZoom,
        "放大界面缩放",
        "zoom in scale ui 放大 界面 缩放",
        &[],
        ZoomInUi
    ),
    shortcut_cmd!(
        "zoom_out_ui",
        AppearanceAndZoom,
        "缩小界面缩放",
        "zoom out scale ui 缩小 界面 缩放",
        &[],
        ZoomOutUi
    ),
    shortcut_cmd!(
        "zoom_reset_ui",
        AppearanceAndZoom,
        "重置界面缩放 (100%)",
        "zoom reset default ui 重置 界面 缩放",
        &[],
        ZoomResetUi
    ),
    // ── 笔记库与系统 ────────────────────────────────────────────────────────
    shortcut_cmd!(
        "manage_vaults",
        VaultAndSystem,
        "管理笔记库 / 切换仓库",
        "vault manage switcher create 笔记库 仓库 管理",
        &[],
        ManageVaults
    ),
    shortcut_cmd!(
        "toggle_vault_switcher",
        VaultAndSystem,
        "打开 / 关闭笔记库切换浮层",
        "vault switcher popover 笔记库 切换 浮层",
        &[],
        ToggleVaultSwitcher
    ),
    shortcut_cmd!(
        "switch_domain_notes",
        VaultAndSystem,
        "切换到笔记工作域",
        "domain notes workspace 笔记 工作域",
        &[],
        SwitchDomainNotes
    ),
    shortcut_cmd!(
        "switch_domain_memory",
        VaultAndSystem,
        "切换到 AI 记忆工作域",
        "domain memory ai workspace 记忆 工作域",
        &[],
        SwitchDomainMemory
    ),
    shortcut_cmd!(
        "open_ai_memory_bindings",
        VaultAndSystem,
        "打开 AI 记忆绑定与 MCP 设置",
        "ai mcp memory binding codex 记忆 绑定 客户端",
        &[],
        OpenAiMemoryBindings
    ),
    shortcut_cmd!(
        "open_cloud_sync_settings",
        VaultAndSystem,
        "打开云同步、WebDAV 与冲突恢复中心",
        "cloud sync webdav pair conflict recovery attachment cache 云同步 配对 冲突 恢复 附件 缓存",
        &[],
        OpenCloudSyncSettings
    ),
    shortcut_cmd!(
        "trigger_cloud_sync",
        VaultAndSystem,
        "立即同步当前笔记库（云同步 / WebDAV）",
        "cloud sync webdav now push pull 立即 同步 云同步",
        &[],
        TriggerCloudSync
    ),
    shortcut_cmd!(
        "open_backup_settings",
        VaultAndSystem,
        "打开备份与恢复设置",
        "backup restore zip webdav schedule retention 备份 恢复 定时 轮转 压缩包",
        &[],
        OpenBackupSettings
    ),
    shortcut_cmd!(
        "create_backup_now",
        VaultAndSystem,
        "立即备份当前笔记库",
        "backup now zip export snapshot webdav 立即 备份 导出 快照",
        &[],
        CreateBackupNow
    ),
    shortcut_cmd!(
        "open_shortcuts_settings",
        VaultAndSystem,
        "打开快捷键设置页",
        "shortcuts hotkeys keybindings settings 快捷键 设置",
        &[],
        OpenShortcutsSettings
    ),
    shortcut_cmd!(
        "trigger_index_scan",
        VaultAndSystem,
        "增量扫描当前库",
        "index scan rescan 增量 扫描 索引",
        &[],
        TriggerIndexScan
    ),
    shortcut_cmd!(
        "rebuild_index",
        VaultAndSystem,
        "重建索引",
        "index rebuild fts 重建 索引",
        &[],
        RebuildIndex
    ),
    shortcut_cmd!(
        "refresh_daemon",
        VaultAndSystem,
        "重新连接后台服务",
        "daemon reconnect status 后台 服务 重连",
        &[],
        RefreshDaemon
    ),
    shortcut_cmd!(
        "check_for_updates",
        VaultAndSystem,
        "检查软件更新",
        "update upgrade release version 更新 升级 检查",
        &[],
        CheckForUpdates
    ),
    shortcut_cmd!(
        "quit_all",
        VaultAndSystem,
        "完全退出 Weftleaf（停止后台服务）",
        "quit exit stop daemon tray 退出 关闭 后台 托盘",
        &[],
        QuitAll
    ),
];

/// Snapshot of `gpui-kit`'s built-in component keybindings captured right after `gpui_kit::init`.
/// Preserving this snapshot allows Weftleaf to rebind or disable application shortcuts live without
/// disturbing native `Input` / `Editor` / `Select` / `Menu` keymaps.
struct BaselineKeyBindings(Vec<KeyBinding>);

impl Global for BaselineKeyBindings {}

/// Snapshots `gpui-kit`'s baseline keybindings and applies the default Weftleaf keymap.
/// Must be called once in `main.rs` immediately after `gpui_kit::init(cx)`.
pub fn init_keybindings(cx: &mut App) {
    let baseline: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(BaselineKeyBindings(baseline));
    apply_keybindings(&ShortcutSettings::default(), cx);
}

/// Rebuilds the live GPUI keymap from `settings`.
///
/// - Restores `gpui-kit` component baseline bindings (text editing, menus, inputs).
/// - Always keeps `Escape -> CloseOverlay` (and `Ctrl+Shift+Z -> Redo` on non-macOS) active so
///   users can always dismiss modals and undo/redo in the editor.
/// - When `settings.enabled` is `true`, binds every effective command shortcut dynamically.
/// - When `settings.enabled` is `false`, all configurable Weftleaf application shortcuts stay unbound.
pub fn apply_keybindings(settings: &ShortcutSettings, cx: &mut App) {
    cx.clear_key_bindings();
    if let Some(baseline) = cx.try_global::<BaselineKeyBindings>() {
        cx.bind_keys(baseline.0.clone());
    }

    let mut app_bindings = Vec::with_capacity(SHORTCUT_COMMANDS.len() + 4);
    app_bindings.push(KeyBinding::new("escape", CloseOverlay, None));
    #[cfg(not(target_os = "macos"))]
    app_bindings.push(KeyBinding::new("ctrl-shift-z", Redo, None));

    if settings.enabled {
        for cmd in SHORTCUT_COMMANDS {
            for chord in settings.effective_bindings(cmd.id, cmd.default_bindings) {
                if let Ok(binding) =
                    KeyBinding::load(&chord, (cmd.make_action)(), None, false, None, cx)
                {
                    app_bindings.push(binding);
                }
            }
        }
    }

    cx.bind_keys(app_bindings);
}

/// Looks up a command's static metadata by its persisted `id`.
pub fn find_command_meta(id: &str) -> Option<&'static ShortcutCommandMeta> {
    SHORTCUT_COMMANDS.iter().find(|cmd| cmd.id == id)
}

/// Formats a command's active shortcut(s) compactly (e.g. `"Ctrl+P / Ctrl+K"`), or `None` when
/// global shortcuts are disabled or the command is unbound.
pub fn effective_shortcut_label_compact(
    settings: &ShortcutSettings,
    command_id: &str,
) -> Option<String> {
    if !settings.enabled {
        return None;
    }
    let meta = find_command_meta(command_id)?;
    let bindings = settings.effective_bindings(meta.id, meta.default_bindings);
    if bindings.is_empty() {
        return None;
    }
    Some(
        bindings
            .iter()
            .map(|b| format_keystroke_compact(b))
            .collect::<Vec<_>>()
            .join(" / "),
    )
}

/// Formats a command's active shortcut(s) with spaced pills (e.g. `"Ctrl + P / Ctrl + K"`),
/// or `None` when global shortcuts are disabled or the command is unbound.
pub fn effective_shortcut_label_display(
    settings: &ShortcutSettings,
    command_id: &str,
) -> Option<String> {
    if !settings.enabled {
        return None;
    }
    let meta = find_command_meta(command_id)?;
    let bindings = settings.effective_bindings(meta.id, meta.default_bindings);
    if bindings.is_empty() {
        return None;
    }
    Some(
        bindings
            .iter()
            .map(|b| format_keystroke_display(b))
            .collect::<Vec<_>>()
            .join(" / "),
    )
}

/// Computes a map from canonical keystroke string -> list of conflicting command IDs
/// whenever two or more commands share the same active keystroke.
pub fn detect_shortcut_conflicts(
    settings: &ShortcutSettings,
) -> HashMap<String, Vec<&'static str>> {
    let mut by_chord: HashMap<String, Vec<&'static str>> = HashMap::new();
    for cmd in SHORTCUT_COMMANDS {
        for chord in settings.effective_bindings(cmd.id, cmd.default_bindings) {
            by_chord.entry(chord).or_default().push(cmd.id);
        }
    }
    by_chord.retain(|_, ids| ids.len() > 1);
    by_chord
}

/// Converts a live GPUI [`Keystroke`] event into Weftleaf's canonical keystroke string.
/// Returns `None` for pure modifier presses or empty keys.
pub fn keystroke_from_gpui(ks: &Keystroke) -> Option<String> {
    if ks.is_modifier_key() || ks.key.trim().is_empty() {
        return None;
    }
    let mut raw = String::new();
    if ks.modifiers.control {
        raw.push_str("ctrl-");
    }
    if ks.modifiers.alt {
        raw.push_str("alt-");
    }
    if ks.modifiers.platform {
        raw.push_str("win-");
    }
    if ks.modifiers.shift {
        raw.push_str("shift-");
    }
    raw.push_str(ks.key.trim());
    canonicalize_keystroke(&raw)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use weftleaf_core::is_safe_assignable_keystroke;

    #[test]
    fn shortcut_catalog_has_unique_ids_valid_defaults_and_unassigned_extras() {
        let mut ids = HashSet::new();
        let mut default_assigned = 0usize;
        let mut default_unassigned = 0usize;

        for cmd in SHORTCUT_COMMANDS {
            assert!(ids.insert(cmd.id), "duplicate command id: {}", cmd.id);
            assert!(!cmd.label.is_empty());
            assert!(!cmd.keywords.is_empty());
            if cmd.default_bindings.is_empty() {
                default_unassigned += 1;
            } else {
                default_assigned += 1;
                for raw in cmd.default_bindings {
                    let canonical = canonicalize_keystroke(raw)
                        .unwrap_or_else(|| panic!("invalid default binding {raw} on {}", cmd.id));
                    assert_eq!(
                        canonical, *raw,
                        "default binding should already be canonical"
                    );
                    assert!(
                        is_safe_assignable_keystroke(&canonical),
                        "default binding {raw} must be safe"
                    );
                }
            }
        }

        assert_eq!(default_assigned, 18);
        assert!(
            default_unassigned >= 40,
            "expected rich set of default-unassigned commands, got {default_unassigned}"
        );
    }

    #[test]
    fn default_shortcuts_have_zero_conflicts() {
        let conflicts = detect_shortcut_conflicts(&ShortcutSettings::default());
        assert!(
            conflicts.is_empty(),
            "built-in default shortcuts must not conflict: {conflicts:?}"
        );
    }

    #[test]
    fn detects_conflicts_when_two_commands_share_a_chord() {
        let mut settings = ShortcutSettings::default();
        settings.add_binding("insert_bold", &[], "ctrl-s").unwrap();
        let conflicts = detect_shortcut_conflicts(&settings);
        let shared = conflicts.get("ctrl-s").expect("expected ctrl-s conflict");
        assert!(shared.contains(&"save_document"));
        assert!(shared.contains(&"insert_bold"));
    }

    #[test]
    fn compact_label_hides_when_global_switch_is_disabled() {
        let mut settings = ShortcutSettings::default();
        assert_eq!(
            effective_shortcut_label_compact(&settings, "quick_open").as_deref(),
            Some("Ctrl+P / Ctrl+K")
        );
        assert_eq!(
            effective_shortcut_label_compact(&settings, "insert_bold"),
            None
        );
        settings.enabled = false;
        assert_eq!(
            effective_shortcut_label_compact(&settings, "quick_open"),
            None
        );
    }
}
