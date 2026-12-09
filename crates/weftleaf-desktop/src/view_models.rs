use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::{Image, ImageFormat};
use weftleaf_core::{
    BufferRevision, DirectoryEntry, DirectoryEntryKind, DirectoryListing, DocumentReadMode,
    DocumentSnapshotSummary, DocumentWriteOptions, ErrorCode, FilePreviewContent, ImageDimensions,
    LineEnding, LocalImageFormat, OpenedDocument, OpenedFilePreview, OperationId, QuickOpenItem,
    RecoveryDraftSummary, ResolvedLinkTarget, SaveDocumentRequest, SnapshotId, SourceId,
    SourceRevision, TextEncodingInfo, VaultId, render_memory_markdown,
};

use crate::icons::WeftleafIcon;
use crate::split_panes::PaneId;
use crate::tabs::{TabId, TabTarget};
use weftleaf_markdown::MermaidDisplayMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Saved,
    Unsaved,
    Saving,
    Conflict {
        expected_revision: SourceRevision,
        observed_revision: Option<SourceRevision>,
        recovery_ref: String,
        reason: String,
    },
    CommittedWithConflict {
        conflicting_backup_ref: String,
    },
    Error {
        code: ErrorCode,
        message: String,
        operation_id: Option<OperationId>,
    },
}

impl SaveState {
    pub fn badge_label(&self) -> &'static str {
        match self {
            Self::Saved => "已保存",
            Self::Unsaved => "未保存",
            Self::Saving => "保存中…",
            Self::Conflict { .. } => "存在冲突",
            Self::CommittedWithConflict { .. } => "已保存（存在竞争副本）",
            Self::Error { .. } => "保存失败",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChangeNotice {
    ModifiedExternally { observed_revision: SourceRevision },
    DeletedExternally,
}

#[derive(Debug, Clone)]
pub struct EditorSession {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub base_revision: SourceRevision,
    pub buffer_revision: BufferRevision,
    pub encoding: TextEncodingInfo,
    pub read_mode: DocumentReadMode,
    pub degraded_notice: Option<String>,
    pub explicit_eol_override: Option<LineEnding>,
    pub dirty: bool,
    pub save_state: SaveState,
    pub external_notice: Option<ExternalChangeNotice>,
    pub pending_recovery: Option<RecoveryDraftSummary>,
    pending_save: Option<(BufferRevision, Arc<SaveDocumentRequest>)>,
    pub last_recovery_saved_rev: Option<BufferRevision>,
}

impl EditorSession {
    pub fn from_opened(doc: OpenedDocument) -> Self {
        Self {
            vault_id: doc.vault_id,
            source_id: doc.source_id,
            relative_path: doc.relative_path,
            base_revision: doc.revision,
            buffer_revision: BufferRevision::new(1),
            encoding: doc.encoding,
            read_mode: doc.read_mode,
            degraded_notice: doc.degraded_notice,
            explicit_eol_override: None,
            dirty: false,
            save_state: SaveState::Saved,
            external_notice: None,
            pending_recovery: doc.pending_recovery,
            pending_save: None,
            last_recovery_saved_rev: None,
        }
    }

    pub fn needs_flush(&self) -> bool {
        self.dirty || matches!(self.save_state, SaveState::Saving)
    }

    pub fn can_auto_save(&self) -> bool {
        !self.is_readonly()
            && self.external_notice.is_none()
            && !matches!(
                self.save_state,
                SaveState::Conflict { .. }
                    | SaveState::CommittedWithConflict { .. }
                    | SaveState::Error { .. }
            )
    }

    pub fn begin_save(
        &mut self,
        content: impl FnOnce() -> String,
        sync_filename_with_title: bool,
    ) -> (BufferRevision, Arc<SaveDocumentRequest>) {
        self.save_state = SaveState::Saving;
        self.pending_save
            .get_or_insert_with(|| {
                (
                    self.buffer_revision,
                    Arc::new(SaveDocumentRequest {
                        vault_id: self.vault_id,
                        source_id: self.source_id,
                        expected_revision: self.base_revision.clone(),
                        content: content(),
                        encoding: self.encoding,
                        operation_id: OperationId::new(),
                        options: DocumentWriteOptions {
                            line_ending_override: self.explicit_eol_override,
                            sync_filename_with_title,
                        },
                    }),
                )
            })
            .clone()
    }

    pub fn pending_save_id(&self) -> Option<OperationId> {
        self.pending_save.as_ref().map(|(_, req)| req.operation_id)
    }

    pub fn clear_pending_save(&mut self) {
        self.pending_save = None;
    }

    pub fn acknowledge_save(
        &mut self,
        new_revision: SourceRevision,
        saved_buffer_rev: BufferRevision,
        saved_eol: Option<LineEnding>,
    ) {
        self.clear_pending_save();
        self.base_revision = new_revision;
        if let Some(eol) = saved_eol {
            self.encoding.line_ending = eol;
            self.read_mode = DocumentReadMode::Editable;
            if self.explicit_eol_override == saved_eol {
                self.explicit_eol_override = None;
            }
        }
        self.dirty = self.buffer_revision != saved_buffer_rev;
        self.save_state = if self.dirty {
            SaveState::Unsaved
        } else {
            SaveState::Saved
        };
    }

    pub fn is_readonly(&self) -> bool {
        match self.read_mode {
            DocumentReadMode::Editable => false,
            DocumentReadMode::ReadOnlyLargeFile { .. } => true,
            DocumentReadMode::ReadOnlyMixedLineEndings { .. } => {
                self.explicit_eol_override.is_none()
            }
        }
    }

    pub fn encoding_badge(&self) -> String {
        let bom = if self.encoding.has_utf8_bom {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let eol = self
            .explicit_eol_override
            .unwrap_or(self.encoding.line_ending)
            .label();
        format!("{bom} · {eol}")
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::enum_variant_names)]
pub enum PendingNavigation {
    OpenDocument {
        relative_path: String,
        target_line: Option<u32>,
        record_history: bool,
    },
    OpenCanvas {
        relative_path: String,
        record_history: bool,
    },
    OpenFilePreview {
        relative_path: String,
        record_history: bool,
    },
    OpenPathInNewTab {
        relative_path: String,
        target_line: Option<u32>,
    },
    SwitchTab(TabId),
    NewEmptyTab,
    CloseTab(TabId),
    CloseOtherTabs(TabId),
    CloseTabsToRight(TabId),
    CloseAllTabs,
    CloseSplitPane(PaneId),
    OpenInNewWindow {
        target: TabTarget,
        view_mode: ViewMode,
        mermaid_mode: MermaidDisplayMode,
        close_source: Option<(PaneId, TabId)>,
    },
    CloseWindow,
    FullQuit,
    RestartAndInstall,
    OpenGraph,
    OpenVault(String),
    HistoryBack,
    HistoryForward,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ImageZoomMode {
    #[default]
    Fit,
    Scale(f32),
}

impl ImageZoomMode {
    const STEPS: &'static [f32] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

    pub fn is_fit(self) -> bool {
        matches!(self, Self::Fit)
    }

    pub fn toggle_fit_actual(self) -> Self {
        match self {
            Self::Fit => Self::Scale(1.0),
            Self::Scale(_) => Self::Fit,
        }
    }

    pub fn zoom_in(self) -> Self {
        let cur = match self {
            Self::Fit => 1.0,
            Self::Scale(s) => s,
        };
        let next = Self::STEPS
            .iter()
            .copied()
            .find(|&s| s > cur + 0.01)
            .unwrap_or(*Self::STEPS.last().unwrap_or(&4.0));
        Self::Scale(next)
    }

    pub fn zoom_out(self) -> Self {
        let cur = match self {
            Self::Fit => 1.0,
            Self::Scale(s) => s,
        };
        let prev = Self::STEPS
            .iter()
            .rev()
            .copied()
            .find(|&s| s < cur - 0.01)
            .unwrap_or(Self::STEPS[0]);
        Self::Scale(prev)
    }

    pub fn label(self) -> String {
        match self {
            Self::Fit => "适应".to_string(),
            Self::Scale(s) => format!("{}%", (s * 100.0).round() as i32),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageBackdrop {
    #[default]
    Neutral,
    Light,
    Dark,
}

impl ImageBackdrop {
    pub fn cycle(self) -> Self {
        match self {
            Self::Neutral => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::Neutral,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Neutral => "默认底",
            Self::Light => "浅色底",
            Self::Dark => "深色底",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewSubMode {
    #[default]
    Visual,
    Raw,
}

#[derive(Clone)]
pub struct FilePreviewSession {
    pub preview: OpenedFilePreview,
    pub gpui_image: Option<Arc<Image>>,
    pub image_zoom: ImageZoomMode,
    pub image_backdrop: ImageBackdrop,
    pub sub_mode: PreviewSubMode,
}

impl FilePreviewSession {
    pub fn from_opened(preview: OpenedFilePreview) -> Self {
        let gpui_image = match &preview.content {
            FilePreviewContent::Image { format, bytes, .. } => {
                let fmt = match format {
                    LocalImageFormat::Png => ImageFormat::Png,
                    LocalImageFormat::Jpeg => ImageFormat::Jpeg,
                    LocalImageFormat::Gif => ImageFormat::Gif,
                    LocalImageFormat::Webp => ImageFormat::Webp,
                    LocalImageFormat::Bmp => ImageFormat::Bmp,
                    LocalImageFormat::Svg => ImageFormat::Svg,
                    LocalImageFormat::Ico => ImageFormat::Ico,
                    LocalImageFormat::Tiff => ImageFormat::Tiff,
                };
                Some(Arc::new(Image::from_bytes(fmt, bytes.clone())))
            }
            _ => None,
        };
        Self {
            preview,
            gpui_image,
            image_zoom: ImageZoomMode::Fit,
            image_backdrop: ImageBackdrop::Neutral,
            sub_mode: PreviewSubMode::Visual,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    /// Read-only rendered view: always stays rendered; text is selectable and copyable, never editable.
    Reading,
    #[default]
    /// Raw Markdown source editor (centered reading measure).
    Source,
    /// Live preview: rendered view with in-place click-to-edit (Obsidian-style "实时阅览").
    Preview,
}

impl ViewMode {
    pub const ALL: &'static [Self] = &[Self::Reading, Self::Preview, Self::Source];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reading" => Self::Reading,
            "preview" => Self::Preview,
            _ => Self::Source,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Reading => "reading",
            Self::Source => "source",
            Self::Preview => "preview",
        }
    }

    /// Whether this mode renders Markdown via `MarkdownView` (both Reading and Live Preview).
    pub fn is_rendered(self) -> bool {
        matches!(self, Self::Reading | Self::Preview)
    }

    /// Whether this mode is read-only rendered Reading view.
    pub fn is_reading(self) -> bool {
        matches!(self, Self::Reading)
    }

    /// Whether this mode is editable rendered Live Preview.
    pub fn is_editable_preview(self) -> bool {
        matches!(self, Self::Preview)
    }

    /// Whether this mode is raw Markdown source editing.
    pub fn is_source(self) -> bool {
        matches!(self, Self::Source)
    }

    /// Toggles editability while staying rendered (main header button & `Ctrl+Shift+V`):
    /// - `Reading` <-> `Preview` (always stays rendered)
    /// - `Source` -> `Reading`
    pub fn toggle_editable(self) -> Self {
        match self {
            Self::Reading => Self::Preview,
            Self::Preview | Self::Source => Self::Reading,
        }
    }

    /// Icon shown on the top-right note header toggle button (represents the target action,
    /// matching Obsidian: pencil when in Reading view, book when in Live Preview or Source mode).
    pub fn header_toggle_icon(self) -> WeftleafIcon {
        match self {
            Self::Reading => WeftleafIcon::PenLine,
            Self::Preview | Self::Source => WeftleafIcon::BookOpen,
        }
    }

    pub fn header_toggle_tooltip(self) -> &'static str {
        match self {
            Self::Reading => "当前：阅读视图（仅可复制）· 点击切换到编辑模式 (Ctrl+Shift+V)",
            Self::Preview => "当前：实时阅览（可编辑）· 点击切换到阅读视图 (Ctrl+Shift+V)",
            Self::Source => "当前：源码模式 · 点击切换到阅读视图 (Ctrl+Shift+V)",
        }
    }

    pub fn status_bar_tooltip(self) -> &'static str {
        match self {
            Self::Reading => "当前：阅读视图 · 点击切换视图模式",
            Self::Preview => "当前：实时阅览 · 点击切换视图模式",
            Self::Source => "当前：源码模式 · 点击切换视图模式",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Reading => "阅读视图",
            Self::Source => "源码模式",
            Self::Preview => "实时阅览",
        }
    }

    pub fn icon(self) -> WeftleafIcon {
        match self {
            Self::Reading => WeftleafIcon::BookOpen,
            Self::Source => WeftleafIcon::Code,
            Self::Preview => WeftleafIcon::PenLine,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarTab {
    #[default]
    Files,
    Favorites,
}

/// Filters a vault's ordered favorite paths by a case-insensitive substring query
/// matching either the display label or the full vault-relative path.
pub fn filter_favorite_paths<'a>(favorites: &'a [String], query: &str) -> Vec<&'a String> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return favorites.iter().collect();
    }
    favorites
        .iter()
        .filter(|rel| {
            let file_name = rel.rsplit('/').next().unwrap_or(rel.as_str());
            rel.to_lowercase().contains(&needle) || file_name.to_lowercase().contains(&needle)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    Backlinks,
    OutgoingLinks,
    Tags,
    Properties,
    #[default]
    Outline,
}

impl InspectorTab {
    pub const ALL: &'static [Self] = &[
        Self::Backlinks,
        Self::OutgoingLinks,
        Self::Tags,
        Self::Properties,
        Self::Outline,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Backlinks => "inspector-tab-backlinks",
            Self::OutgoingLinks => "inspector-tab-outgoing",
            Self::Tags => "inspector-tab-tags",
            Self::Properties => "inspector-tab-properties",
            Self::Outline => "inspector-tab-outline",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Backlinks => "反向链接",
            Self::OutgoingLinks => "出链",
            Self::Tags => "标签",
            Self::Properties => "笔记属性",
            Self::Outline => "大纲",
        }
    }

    pub const fn icon(self) -> WeftleafIcon {
        match self {
            Self::Backlinks => WeftleafIcon::LinkIncoming,
            Self::OutgoingLinks => WeftleafIcon::LinkOutgoing,
            Self::Tags => WeftleafIcon::Tags,
            Self::Properties => WeftleafIcon::Archive,
            Self::Outline => WeftleafIcon::ListOutline,
        }
    }
}

/// Ordering applied to every loaded level of the sidebar file tree.
/// Folders always come before files, mirroring common file explorers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileSortOrder {
    #[default]
    NameAsc,
    NameDesc,
    ModifiedNewest,
    ModifiedOldest,
    CreatedNewest,
    CreatedOldest,
}

impl FileSortOrder {
    /// Grouped menu layout rendered in the sidebar sort dropdown.
    pub const GROUPS: &'static [&'static [Self]] = &[
        &[Self::NameAsc, Self::NameDesc],
        &[Self::ModifiedNewest, Self::ModifiedOldest],
        &[Self::CreatedNewest, Self::CreatedOldest],
    ];

    #[cfg(test)]
    pub fn cycle(self) -> Self {
        match self {
            Self::NameAsc => Self::NameDesc,
            Self::NameDesc => Self::ModifiedNewest,
            Self::ModifiedNewest => Self::ModifiedOldest,
            Self::ModifiedOldest => Self::CreatedNewest,
            Self::CreatedNewest => Self::CreatedOldest,
            Self::CreatedOldest => Self::NameAsc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NameAsc => "文件名 (A-Z)",
            Self::NameDesc => "文件名 (Z-A)",
            Self::ModifiedNewest => "编辑时间 (从新到旧)",
            Self::ModifiedOldest => "编辑时间 (从旧到新)",
            Self::CreatedNewest => "创建时间 (从新到旧)",
            Self::CreatedOldest => "创建时间 (从旧到新)",
        }
    }

    pub fn is_descending(self) -> bool {
        matches!(
            self,
            Self::NameDesc | Self::ModifiedNewest | Self::CreatedNewest
        )
    }

    fn compare(self, a: &DirectoryEntry, b: &DirectoryEntry) -> Ordering {
        let a_dir = a.kind == DirectoryEntryKind::Directory;
        let b_dir = b.kind == DirectoryEntryKind::Directory;
        if a_dir != b_dir {
            return b_dir.cmp(&a_dir);
        }
        let by_name = || {
            natural_cmp_str(sort_display_name(a), sort_display_name(b))
                .then_with(|| natural_cmp_str(&a.name, &b.name))
                .then_with(|| a.name.cmp(&b.name))
        };
        match self {
            Self::NameAsc => by_name(),
            Self::NameDesc => by_name().reverse(),
            Self::ModifiedNewest => b
                .modified_unix_ms
                .cmp(&a.modified_unix_ms)
                .then_with(by_name),
            Self::ModifiedOldest => a
                .modified_unix_ms
                .cmp(&b.modified_unix_ms)
                .then_with(by_name),
            Self::CreatedNewest => b.created_unix_ms.cmp(&a.created_unix_ms).then_with(by_name),
            Self::CreatedOldest => a.created_unix_ms.cmp(&b.created_unix_ms).then_with(by_name),
        }
    }

    pub fn sort(self, entries: &mut [DirectoryEntry]) {
        entries.sort_by(|a, b| self.compare(a, b));
    }
}

fn sort_display_name(entry: &DirectoryEntry) -> &str {
    if entry.kind == DirectoryEntryKind::MarkdownFile
        && let Some(dot) = entry.name.rfind('.')
    {
        let ext = &entry.name[dot..];
        if ext.eq_ignore_ascii_case(".md") || ext.eq_ignore_ascii_case(".markdown") {
            return &entry.name[..dot];
        }
    }
    &entry.name
}

/// Case-insensitive natural string comparison so numbered siblings sort in human order:
/// `未命名` < `未命名 1` < `未命名 2` < `未命名 10`.
fn natural_cmp_str(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();

    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut a_digits = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        a_digits.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut b_digits = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        b_digits.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let a_trim = a_digits.trim_start_matches('0');
                let b_trim = b_digits.trim_start_matches('0');
                let num_ord = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim))
                    .then_with(|| a_digits.len().cmp(&b_digits.len()));
                if num_ord != Ordering::Equal {
                    return num_ord;
                }
            }
            (Some(ac), Some(bc)) => {
                ai.next();
                bi.next();
                let char_ord = ac.to_lowercase().cmp(bc.to_lowercase());
                if char_ord != Ordering::Equal {
                    return char_ord;
                }
            }
        }
    }
}

/// Lazily loaded, collapsible directory tree shown in the sidebar.
///
/// Only directories the user expanded (plus the vault root) are listed, so the
/// cache is bounded by what has actually been browsed. `generation` changes
/// whenever the tree is reset so late listing responses can be discarded.
#[derive(Debug, Default)]
pub struct FileTree {
    generation: u64,
    children: HashMap<String, DirectoryListing>,
    expanded: HashSet<String>,
    loading: HashSet<String>,
    /// Remaining directory budget for an in-flight bounded "expand all" cascade.
    expand_all_budget: usize,
}

impl FileTree {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.children.clear();
        self.expanded.clear();
        self.loading.clear();
        self.expand_all_budget = 0;
    }

    pub fn children(&self, dir: &str) -> Option<&[DirectoryEntry]> {
        self.children
            .get(dir)
            .map(|listing| listing.entries.as_slice())
    }

    pub fn next_offset(&self, dir: &str) -> Option<usize> {
        self.children.get(dir)?.next_offset
    }

    pub fn is_loaded(&self, dir: &str) -> bool {
        self.children.contains_key(dir)
    }

    pub fn is_loading(&self, dir: &str) -> bool {
        self.loading.contains(dir)
    }

    pub fn is_expanded(&self, dir: &str) -> bool {
        self.expanded.contains(dir)
    }

    pub fn has_expanded(&self) -> bool {
        !self.expanded.is_empty()
    }

    /// True when the loaded vault root contains at least one subdirectory that
    /// can be expanded or collapsed.
    pub fn has_directories(&self) -> bool {
        self.children("").is_some_and(|entries| {
            entries
                .iter()
                .any(|e| e.kind == DirectoryEntryKind::Directory)
        })
    }

    pub fn set_expanded(&mut self, dir: &str, expanded: bool) {
        if expanded {
            self.expanded.insert(dir.to_string());
        } else {
            self.expanded.remove(dir);
        }
    }

    pub fn cancel_expand_all(&mut self) {
        self.expand_all_budget = 0;
    }

    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.expand_all_budget = 0;
    }

    /// Begins a bounded recursive expand-all pass starting from the vault root.
    ///
    /// Already-loaded subdirectories are expanded synchronously; unloaded
    /// subdirectories (within `max_dirs` and `max_depth`) are returned so the
    /// caller can fetch them from the daemon.
    pub fn begin_expand_all(&mut self, max_dirs: usize, max_depth: usize) -> Vec<String> {
        self.expand_all_budget = max_dirs;
        let to_load = self.expand_loaded_descendants("", max_depth);
        if to_load.is_empty() && self.loading.is_empty() {
            self.expand_all_budget = 0;
        }
        to_load
    }

    /// Continues an active expand-all cascade after `dir` finishes loading.
    pub fn continue_expand_all_for(&mut self, dir: &str, max_depth: usize) -> Vec<String> {
        if self.expand_all_budget == 0 {
            return Vec::new();
        }
        if !dir.is_empty() && !self.expanded.contains(dir) {
            return Vec::new();
        }
        self.expand_loaded_descendants(dir, max_depth)
    }

    /// Clears any remaining expand-all budget once no directory loads are in flight.
    pub fn settle_expand_all_if_idle(&mut self) {
        if self.loading.is_empty() {
            self.expand_all_budget = 0;
        }
    }

    fn expand_loaded_descendants(&mut self, start_dir: &str, max_depth: usize) -> Vec<String> {
        let mut to_load = Vec::new();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(start_dir.to_string());

        while let Some(dir) = queue.pop_front() {
            if self.expand_all_budget == 0 {
                break;
            }
            let Some(entries) = self.children(&dir) else {
                continue;
            };
            let subdirs: Vec<String> = entries
                .iter()
                .filter(|e| e.kind == DirectoryEntryKind::Directory)
                .map(|e| e.relative_path.clone())
                .collect();
            for sub in subdirs {
                if self.expand_all_budget == 0 {
                    break;
                }
                let depth = sub.matches('/').count();
                if depth >= max_depth {
                    continue;
                }
                if self.expanded.insert(sub.clone()) {
                    self.expand_all_budget = self.expand_all_budget.saturating_sub(1);
                }
                if self.children.contains_key(&sub) {
                    queue.push_back(sub);
                } else if !self.loading.contains(&sub) {
                    to_load.push(sub);
                }
            }
        }

        to_load
    }

    /// Directories whose listings should be refreshed: the root plus every
    /// expanded folder that has been loaded before.
    pub fn refresh_targets(&self) -> Vec<String> {
        let mut dirs: Vec<String> = std::iter::once(String::new())
            .chain(
                self.expanded
                    .iter()
                    .filter(|d| self.children.contains_key(d.as_str()))
                    .cloned(),
            )
            .collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }

    pub fn mark_loading(&mut self, dir: &str) {
        self.loading.insert(dir.to_string());
    }

    pub fn finish_loading(&mut self, dir: &str) {
        self.loading.remove(dir);
    }

    pub fn insert_listing(
        &mut self,
        mut page: DirectoryListing,
        offset: usize,
        order: FileSortOrder,
    ) {
        if offset > 0 {
            let Some(previous) = self.children.get_mut(&page.relative_dir) else {
                return;
            };
            if previous.next_offset != Some(offset) {
                return;
            }
            // Files can move across the page boundary between two listings.
            let incoming: HashSet<&str> = page
                .entries
                .iter()
                .map(|e| e.relative_path.as_str())
                .collect();
            previous
                .entries
                .retain(|e| !incoming.contains(e.relative_path.as_str()));
            previous.entries.append(&mut page.entries);
            previous.next_offset = page.next_offset;
            previous.total_count = page.total_count;
            order.sort(&mut previous.entries);
        } else {
            order.sort(&mut page.entries);
            self.children.insert(page.relative_dir.clone(), page);
        }
    }

    pub fn resort(&mut self, order: FileSortOrder) {
        for listing in self.children.values_mut() {
            order.sort(&mut listing.entries);
        }
    }
}

/// Parent directory of a vault-relative path (`""` for the vault root).
pub fn parent_dir(relative_path: &str) -> &str {
    relative_path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("")
}

/// Every ancestor directory of a vault-relative path, outermost first,
/// excluding the vault root.
pub fn ancestor_dirs(relative_path: &str) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut current = parent_dir(relative_path);
    while !current.is_empty() {
        dirs.push(current.to_string());
        current = parent_dir(current);
    }
    dirs.reverse();
    dirs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    About,
    #[default]
    Appearance,
    Interface,
    Editor,
    FilesAndLinks,
    CloudSync,
    Backup,
    AiAndMemory,
    Shortcuts,
}

impl SettingsSection {
    pub const ALL: &'static [Self] = &[
        Self::About,
        Self::Appearance,
        Self::Interface,
        Self::Editor,
        Self::FilesAndLinks,
        Self::CloudSync,
        Self::Backup,
        Self::AiAndMemory,
        Self::Shortcuts,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::About => 0,
            Self::Appearance => 1,
            Self::Interface => 2,
            Self::Editor => 3,
            Self::FilesAndLinks => 4,
            Self::CloudSync => 5,
            Self::Backup => 6,
            Self::AiAndMemory => 7,
            Self::Shortcuts => 8,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::About => "关于",
            Self::Appearance => "外观",
            Self::Interface => "界面",
            Self::Editor => "编辑器",
            Self::FilesAndLinks => "文件与链接",
            Self::CloudSync => "云同步",
            Self::Backup => "备份与恢复",
            Self::AiAndMemory => "AI 与记忆",
            Self::Shortcuts => "快捷键",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::About => "版本信息、软件更新、后台服务与恢复默认配置",
            Self::Appearance => "主题配色、颜色模式与字体排版设置",
            Self::Interface => "工作区默认视图、侧栏布局与整体缩放比例",
            Self::Editor => "源码编辑与阅读预览的字号、行高、版面与显示规则",
            Self::FilesAndLinks => "笔记库目录、实时自动保存、恢复草稿与派生索引",
            Self::CloudSync => "自托管云同步 / WebDAV 双向同步、冲突恢复中心与附件空间治理",
            Self::Backup => "本地与 WebDAV 手动/定时 ZIP 备份、保留轮转与带自动保护的安全恢复",
            Self::AiAndMemory => "外部 AI 总开关、一次接入客户端与允许自动识别的开发目录",
            Self::Shortcuts => "全局快捷键开关、自定义组合键绑定、冲突检测与按条件筛选",
        }
    }

    pub const fn status_badge(self) -> Option<&'static str> {
        match self {
            Self::CloudSync => Some("Beta"),
            Self::AiAndMemory => Some("开发中"),
            _ => None,
        }
    }
}

/// Payload for the full-window image lightbox modal preview.
#[derive(Clone)]
pub struct ImageLightboxState {
    pub image: Arc<Image>,
    pub title: String,
    pub dimensions: Option<ImageDimensions>,
}

impl std::fmt::Debug for ImageLightboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageLightboxState")
            .field("image_id", &self.image.id())
            .field("title", &self.title)
            .field("dimensions", &self.dimensions)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct MoveDocumentModalState {
    pub relative_path: String,
    pub current_dir: String,
    pub folders: Vec<String>,
    pub selected: usize,
    pub loading: bool,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MergeNoteModalState {
    pub source_relative_path: String,
    pub candidates: Vec<QuickOpenItem>,
    pub selected: usize,
    pub delete_source: bool,
    pub loading: bool,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionHistoryViewMode {
    Preview,
    Diff,
}

#[derive(Debug, Clone)]
pub struct VersionHistoryModalState {
    pub relative_path: String,
    pub current_revision: Option<SourceRevision>,
    pub current_content: String,
    pub read_only: bool,
    pub snapshots: Vec<DocumentSnapshotSummary>,
    pub selected_id: Option<SnapshotId>,
    pub selected_content: Option<String>,
    pub loading_list: bool,
    pub loading_snapshot: bool,
    pub busy: bool,
    pub view_mode: VersionHistoryViewMode,
    pub error: Option<String>,
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PropertyValueKind {
    #[default]
    Text,
    List,
    Boolean,
    Number,
}

impl PropertyValueKind {
    pub const ALL: &'static [Self] = &[Self::Text, Self::List, Self::Boolean, Self::Number];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::List => "列表",
            Self::Boolean => "布尔",
            Self::Number => "数字",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AddPropertyModalState {
    pub relative_path: String,
    pub value_kind: PropertyValueKind,
    pub bool_value: bool,
    pub append_to_existing_list: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ActiveOverlay {
    QuickOpen,
    QuickCapture,
    GlobalSearch,
    CommandPalette,
    Settings,
    VaultManager,
    ImageLightbox(ImageLightboxState),
    AmbiguousLink {
        raw_target: String,
        candidates: Vec<ResolvedLinkTarget>,
    },
    UnresolvedLink {
        raw_target: String,
        suggested_path: String,
    },
    RenameDocument {
        relative_path: String,
        is_markdown: bool,
        error: Option<String>,
    },
    MoveDocument(MoveDocumentModalState),
    MergeNote(MergeNoteModalState),
    VersionHistory(VersionHistoryModalState),
    AddProperty(AddPropertyModalState),
    ConfirmDeleteDocument {
        relative_path: String,
    },
    ExportPdf(crate::pdf_export::PdfExportDialogState),
}

#[derive(Debug, Clone)]
pub struct StaleLocateNotice {
    pub relative_path: String,
    pub expected_revision: SourceRevision,
    pub current_revision: Option<SourceRevision>,
    pub deleted: bool,
    pub relocated_line: Option<u32>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavTarget {
    Note(String),
    Graph,
}

/// Bounded in-session navigation history for Back (`Alt+Left`) / Forward (`Alt+Right`).
#[derive(Debug, Clone, Default)]
pub struct NavigationHistory {
    back: Vec<NavTarget>,
    forward: Vec<NavTarget>,
}

impl NavigationHistory {
    const MAX_LEN: usize = 64;

    pub fn push_visit(&mut self, previous: NavTarget) {
        if self.back.last().is_some_and(|p| p == &previous) {
            return;
        }
        self.back.push(previous);
        if self.back.len() > Self::MAX_LEN {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn go_back(&mut self, current: Option<NavTarget>) -> Option<NavTarget> {
        let target = self.back.pop()?;
        if let Some(cur) = current {
            self.forward.push(cur);
            if self.forward.len() > Self::MAX_LEN {
                self.forward.remove(0);
            }
        }
        Some(target)
    }

    pub fn go_forward(&mut self, current: Option<NavTarget>) -> Option<NavTarget> {
        let target = self.forward.pop()?;
        if let Some(cur) = current {
            self.back.push(cur);
            if self.back.len() > Self::MAX_LEN {
                self.back.remove(0);
            }
        }
        Some(target)
    }

    pub fn rename_note(&mut self, old_path: &str, new_path: &str) {
        for slot in self.back.iter_mut().chain(self.forward.iter_mut()) {
            if let NavTarget::Note(path) = slot
                && path.eq_ignore_ascii_case(old_path)
            {
                *path = new_path.to_string();
            }
        }
    }

    pub fn remove_note(&mut self, deleted_path: &str) {
        self.back.retain(|slot| {
            !matches!(slot, NavTarget::Note(path) if path.eq_ignore_ascii_case(deleted_path))
        });
        self.forward.retain(|slot| {
            !matches!(slot, NavTarget::Note(path) if path.eq_ignore_ascii_case(deleted_path))
        });
    }

    pub fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }
}

/// Returns the initial Markdown body for a newly created note.
///
/// Memory vaults receive the structured memory entry template; normal notes (both untitled and
/// explicitly named) always start with an empty body because the top non-source inline title
/// represents the note title independently of body Markdown headings.
pub(crate) fn initial_new_note_content(is_memory_vault: bool) -> String {
    if is_memory_vault {
        return render_memory_markdown(
            "新记忆条目",
            "一句话说明这条记忆何时生效",
            "记录事实、原因及后续应用方式。\n",
        );
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        path: &str,
        kind: DirectoryEntryKind,
        modified: Option<i64>,
        created: Option<i64>,
    ) -> DirectoryEntry {
        DirectoryEntry {
            relative_path: path.to_string(),
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            kind,
            size_bytes: 0,
            modified_unix_ms: modified,
            created_unix_ms: created,
            display_title: None,
        }
    }

    fn names(entries: &[DirectoryEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn sort_keeps_folders_first_in_every_order() {
        let base = vec![
            entry("b.md", DirectoryEntryKind::MarkdownFile, Some(30), Some(5)),
            entry("Zeta", DirectoryEntryKind::Directory, Some(10), Some(50)),
            entry("a.md", DirectoryEntryKind::MarkdownFile, Some(10), Some(40)),
            entry("alpha", DirectoryEntryKind::Directory, Some(20), Some(15)),
            entry("信息熵.md", DirectoryEntryKind::MarkdownFile, None, None),
        ];
        let mut v = base.clone();
        FileSortOrder::NameAsc.sort(&mut v);
        assert_eq!(names(&v), ["alpha", "Zeta", "a.md", "b.md", "信息熵.md"]);

        let mut v = base.clone();
        FileSortOrder::NameDesc.sort(&mut v);
        assert_eq!(names(&v), ["Zeta", "alpha", "信息熵.md", "b.md", "a.md"]);

        let mut v = base.clone();
        FileSortOrder::ModifiedNewest.sort(&mut v);
        assert_eq!(names(&v), ["alpha", "Zeta", "b.md", "a.md", "信息熵.md"]);

        let mut v = base.clone();
        FileSortOrder::ModifiedOldest.sort(&mut v);
        assert_eq!(names(&v), ["Zeta", "alpha", "信息熵.md", "a.md", "b.md"]);

        let mut v = base.clone();
        FileSortOrder::CreatedNewest.sort(&mut v);
        assert_eq!(names(&v), ["Zeta", "alpha", "a.md", "b.md", "信息熵.md"]);

        let mut v = base;
        FileSortOrder::CreatedOldest.sort(&mut v);
        assert_eq!(names(&v), ["alpha", "Zeta", "信息熵.md", "b.md", "a.md"]);
    }

    #[test]
    fn sort_order_groups_and_cycle_cover_all_six_variants() {
        let mut o = FileSortOrder::default();
        let mut seen = vec![o];
        for _ in 0..5 {
            o = o.cycle();
            seen.push(o);
        }
        assert_eq!(o.cycle(), FileSortOrder::NameAsc);
        let grouped: Vec<FileSortOrder> = FileSortOrder::GROUPS
            .iter()
            .flat_map(|g| g.iter().copied())
            .collect();
        assert_eq!(seen, grouped);
        assert_eq!(grouped.len(), 6);
    }

    #[test]
    fn ancestors_handle_root_nested_and_unicode_paths() {
        assert!(ancestor_dirs("note.md").is_empty());
        assert_eq!(parent_dir("note.md"), "");
        assert_eq!(
            ancestor_dirs("信息论/编码/信息熵.md"),
            vec!["信息论".to_string(), "信息论/编码".to_string()]
        );
        assert_eq!(parent_dir("信息论/编码/信息熵.md"), "信息论/编码");
    }

    fn page(
        relative_dir: String,
        entries: Vec<DirectoryEntry>,
        next_offset: Option<usize>,
    ) -> DirectoryListing {
        DirectoryListing {
            vault_id: VaultId::new(),
            relative_dir,
            total_count: entries.len(),
            entries,
            next_offset,
        }
    }

    #[test]
    fn later_pages_merge_in_display_order_and_refresh_replaces_them() {
        let mut tree = FileTree::default();
        let file = |name| entry(name, DirectoryEntryKind::MarkdownFile, None, None);
        tree.insert_listing(
            page(String::new(), vec![file("c.md"), file("a.md")], Some(2)),
            0,
            FileSortOrder::NameAsc,
        );
        assert_eq!(tree.next_offset(""), Some(2));
        tree.insert_listing(
            page(String::new(), vec![file("b.md"), file("c.md")], None),
            2,
            FileSortOrder::NameAsc,
        );
        assert_eq!(names(tree.children("").unwrap()), ["a.md", "b.md", "c.md"]);
        assert_eq!(tree.next_offset(""), None);
        tree.insert_listing(
            page(String::new(), vec![file("z.md")], None),
            0,
            FileSortOrder::NameAsc,
        );
        assert_eq!(names(tree.children("").unwrap()), ["z.md"]);
    }

    fn opened_session() -> EditorSession {
        EditorSession::from_opened(OpenedDocument {
            vault_id: VaultId::new(),
            source_id: SourceId::new(),
            relative_path: "note.md".into(),
            revision: SourceRevision::from_bytes(b"base"),
            content: "base".into(),
            encoding: Default::default(),
            size_bytes: 4,
            read_mode: DocumentReadMode::Editable,
            degraded_notice: None,
            pending_recovery: None,
        })
    }

    #[test]
    fn external_change_blocks_auto_save_but_still_requires_confirmation_to_leave() {
        let mut session = opened_session();
        session.dirty = true;
        session.external_notice = Some(ExternalChangeNotice::ModifiedExternally {
            observed_revision: SourceRevision::from_bytes(b"external"),
        });
        assert!(session.needs_flush());
        assert!(!session.can_auto_save());
        session.dirty = false;
        assert!(!session.needs_flush());
        session.save_state = SaveState::Saving;
        assert!(session.needs_flush());
    }

    #[test]
    fn retry_acknowledges_only_the_original_edit() {
        let mut session = opened_session();
        session.dirty = true;
        let (first_rev, first) = session.begin_save(|| "first".into(), true);
        session.buffer_revision = first_rev.next();
        let (retry_rev, retry) =
            session.begin_save(|| panic!("retry must use the original text"), false);
        assert_eq!((retry_rev, retry), (first_rev, first.clone()));
        let disk = SourceRevision::from_bytes(b"first");
        session.acknowledge_save(disk.clone(), retry_rev, None);
        assert!(session.needs_flush());
        assert_eq!(session.save_state, SaveState::Unsaved);
        let (next_rev, next) = session.begin_save(|| "second".into(), false);
        assert_ne!(next.operation_id, first.operation_id);
        assert_eq!(next.expected_revision, disk);
        assert_eq!(next.content, "second");
        session.acknowledge_save(SourceRevision::from_bytes(b"second"), next_rev, None);
        assert!(!session.needs_flush());
    }

    #[test]
    fn tree_reset_bumps_generation_and_clears_state() {
        let mut tree = FileTree::default();
        tree.insert_listing(
            page(
                String::new(),
                vec![entry("docs", DirectoryEntryKind::Directory, None, None)],
                None,
            ),
            0,
            FileSortOrder::NameAsc,
        );
        tree.insert_listing(
            page(
                "docs".to_string(),
                vec![entry(
                    "docs/a.md",
                    DirectoryEntryKind::MarkdownFile,
                    None,
                    None,
                )],
                None,
            ),
            0,
            FileSortOrder::NameAsc,
        );
        tree.set_expanded("docs", true);
        tree.set_expanded("unloaded", true);
        tree.mark_loading("docs");
        assert_eq!(
            tree.refresh_targets(),
            vec![String::new(), "docs".to_string()]
        );

        let generation = tree.generation();
        tree.reset();
        assert_ne!(tree.generation(), generation);
        assert!(!tree.is_loaded(""));
        assert!(!tree.has_expanded());
        assert!(!tree.is_loading("docs"));
    }

    #[test]
    fn collapse_all_keeps_loaded_listings() {
        let mut tree = FileTree::default();
        tree.insert_listing(
            page("docs".to_string(), Vec::new(), None),
            0,
            FileSortOrder::NameAsc,
        );
        tree.set_expanded("docs", true);
        tree.collapse_all();
        assert!(!tree.is_expanded("docs"));
        assert!(tree.is_loaded("docs"));
    }

    #[test]
    fn expand_all_cascades_lazily_respects_bounds_and_cancels_on_collapse() {
        let mut tree = FileTree::default();
        assert!(!tree.has_directories());

        tree.insert_listing(
            page(
                String::new(),
                vec![entry(
                    "note.md",
                    DirectoryEntryKind::MarkdownFile,
                    None,
                    None,
                )],
                None,
            ),
            0,
            FileSortOrder::NameAsc,
        );
        assert!(!tree.has_directories());

        tree.insert_listing(
            page(
                String::new(),
                vec![
                    entry("docs", DirectoryEntryKind::Directory, None, None),
                    entry("notes", DirectoryEntryKind::Directory, None, None),
                ],
                None,
            ),
            0,
            FileSortOrder::NameAsc,
        );
        assert!(tree.has_directories());

        // First expand-all expands root dirs and requests their unloaded listings.
        let to_load = tree.begin_expand_all(10, 4);
        assert_eq!(to_load, vec!["docs".to_string(), "notes".to_string()]);
        assert!(tree.is_expanded("docs"));
        assert!(tree.is_expanded("notes"));
        for dir in &to_load {
            tree.mark_loading(dir);
        }

        // Loading `docs` reveals a nested `docs/sub` which continues the cascade.
        tree.finish_loading("docs");
        tree.insert_listing(
            page(
                "docs".to_string(),
                vec![entry("docs/sub", DirectoryEntryKind::Directory, None, None)],
                None,
            ),
            0,
            FileSortOrder::NameAsc,
        );
        let nested = tree.continue_expand_all_for("docs", 4);
        assert_eq!(nested, vec!["docs/sub".to_string()]);
        assert!(tree.is_expanded("docs/sub"));
        tree.mark_loading("docs/sub");

        // Collapsing mid-flight cancels the cascade so late arrivals do not re-expand.
        tree.collapse_all();
        assert!(!tree.has_expanded());
        tree.finish_loading("docs/sub");
        tree.insert_listing(
            page(
                "docs/sub".to_string(),
                vec![entry(
                    "docs/sub/deep",
                    DirectoryEntryKind::Directory,
                    None,
                    None,
                )],
                None,
            ),
            0,
            FileSortOrder::NameAsc,
        );
        assert!(tree.continue_expand_all_for("docs/sub", 4).is_empty());
        assert!(!tree.is_expanded("docs/sub/deep"));

        // Expanding again reuses cached listings (`docs`, `docs/sub`) and only fetches `notes` + `docs/sub/deep`.
        tree.finish_loading("notes");
        let second_pass = tree.begin_expand_all(10, 4);
        assert!(tree.is_expanded("docs"));
        assert!(tree.is_expanded("docs/sub"));
        assert!(tree.is_expanded("docs/sub/deep"));
        assert!(tree.is_expanded("notes"));
        assert_eq!(
            second_pass,
            vec!["notes".to_string(), "docs/sub/deep".to_string()]
        );

        // Max directory budget bounds expansion.
        tree.collapse_all();
        let bounded = tree.begin_expand_all(1, 4);
        assert_eq!(tree.expanded.len(), 1);
        assert!(bounded.is_empty()); // `docs` is already cached
    }

    #[test]
    fn natural_sort_orders_untitled_notes_numerically() {
        let mut entries = vec![
            entry("未命名 10.md", DirectoryEntryKind::MarkdownFile, None, None),
            entry("未命名 2.md", DirectoryEntryKind::MarkdownFile, None, None),
            entry("未命名.md", DirectoryEntryKind::MarkdownFile, None, None),
            entry("未命名 1.md", DirectoryEntryKind::MarkdownFile, None, None),
        ];
        FileSortOrder::NameAsc.sort(&mut entries);
        assert_eq!(
            names(&entries),
            ["未命名.md", "未命名 1.md", "未命名 2.md", "未命名 10.md"]
        );

        FileSortOrder::NameDesc.sort(&mut entries);
        assert_eq!(
            names(&entries),
            ["未命名 10.md", "未命名 2.md", "未命名 1.md", "未命名.md"]
        );
    }

    #[test]
    fn view_mode_toggle_and_icons_cover_reading_preview_and_source() {
        assert_eq!(
            ViewMode::ALL,
            &[ViewMode::Reading, ViewMode::Preview, ViewMode::Source]
        );
        assert_eq!(ViewMode::Reading.icon(), WeftleafIcon::BookOpen);
        assert_eq!(ViewMode::Preview.icon(), WeftleafIcon::PenLine);
        assert_eq!(ViewMode::Source.icon(), WeftleafIcon::Code);

        assert_eq!(ViewMode::Reading.toggle_editable(), ViewMode::Preview);
        assert_eq!(ViewMode::Preview.toggle_editable(), ViewMode::Reading);
        assert_eq!(ViewMode::Source.toggle_editable(), ViewMode::Reading);
        assert_eq!(
            ViewMode::Reading.header_toggle_icon(),
            WeftleafIcon::PenLine
        );
        assert_eq!(
            ViewMode::Preview.header_toggle_icon(),
            WeftleafIcon::BookOpen
        );
        assert_eq!(
            ViewMode::Source.header_toggle_icon(),
            WeftleafIcon::BookOpen
        );

        assert!(ViewMode::Reading.is_rendered() && ViewMode::Reading.is_reading());
        assert!(ViewMode::Preview.is_rendered() && ViewMode::Preview.is_editable_preview());
        assert!(!ViewMode::Source.is_rendered() && ViewMode::Source.is_source());

        assert_eq!(ViewMode::from_config_str("reading"), ViewMode::Reading);
        assert_eq!(ViewMode::from_config_str("preview"), ViewMode::Preview);
        assert_eq!(ViewMode::from_config_str("source"), ViewMode::Source);
        assert_eq!(ViewMode::from_config_str("split"), ViewMode::Source);
    }

    #[test]
    fn filter_favorite_paths_preserves_order_and_matches_unicode_case_insensitively() {
        let favorites = vec![
            "信息论与编码/平均互信息.md".to_string(),
            "notes/Architecture.md".to_string(),
            "boards/架构白板.canvas".to_string(),
        ];
        assert_eq!(filter_favorite_paths(&favorites, "").len(), 3);
        let hits = filter_favorite_paths(&favorites, "ARCH");
        assert_eq!(hits, vec![&favorites[1]]);
        let cjk = filter_favorite_paths(&favorites, "互信息");
        assert_eq!(cjk, vec![&favorites[0]]);
        assert!(filter_favorite_paths(&favorites, "不存在").is_empty());
    }

    #[test]
    fn initial_new_note_content_leaves_normal_notes_empty() {
        assert_eq!(initial_new_note_content(false), "");
        let mem = initial_new_note_content(true);
        assert!(mem.contains("新记忆条目"));
    }
}
