//! Bespoke Weftleaf icon system ("笺织 · Line-Duotone").
//!
//! Every icon used across the Weftleaf desktop UI — including internal
//! `gpui-component` input/editor search icons — is served from the handcrafted
//! SVG assets in `assets/icons/`, ensuring a cohesive 24×24 optical grid,
//! refined 1.65px calligraphic stroke weight, and subtle ink-wash duotone depth
//! that adapts automatically to light/dark themes and semantic accent colors.

use std::borrow::Cow;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconNamed, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AssetSource, ElementId, ParentElement as _, SharedString, Styled as _, div, px};

/// Explicit pixel sizing scale for Weftleaf UI icons and icon buttons.
///
/// Weftleaf sets `theme.font_size = 14px`, which scales `gpui-component`'s
/// `rem`-based `Size::XSmall` / `Size::Small` / `Size::Medium` down by 14/16
/// (making `Small` icons only `12.25px`). Using explicit `px(...)` sizes keeps
/// every icon crisp, legible, and well-proportioned regardless of `rem` scaling.
pub mod icon_size {
    /// Leftmost navigation ribbon & top-left sidebar toggle icons.
    pub const RIBBON: f32 = 22.0;
    pub const RIBBON_BUTTON: f32 = 36.0;

    /// Standard toolbar icon buttons (top bar, sidebar actions, graph & preview toolbars).
    pub const TOOLBAR: f32 = 20.0;
    pub const TOOLBAR_BUTTON: f32 = 32.0;

    /// Compact icon buttons for secondary headers/footers (inspector close, vault refresh).
    pub const COMPACT: f32 = 18.0;
    pub const COMPACT_BUTTON: f32 = 28.0;

    /// Tight icon buttons inside the bottom status bar.
    pub const STATUS_BAR: f32 = 16.0;
    pub const STATUS_BAR_BUTTON: f32 = 24.0;

    /// Inline header, breadcrumb, input-prefix, and vault-footer icons.
    pub const INLINE: f32 = 18.0;

    /// Leading icons inside list/tree rows (folder chevrons, file-type & archive icons).
    pub const LIST: f32 = 17.0;

    /// Small inline alert/status icons (recovery notice, compact reconnect button).
    pub const BADGE: f32 = 16.0;

    /// Leading icons inside labeled action buttons.
    pub const BUTTON_LABEL: f32 = 17.0;
    /// Leading icons inside prominent hero CTA buttons (welcome empty state).
    pub const BUTTON_HERO: f32 = 19.0;

    /// Large hero icons in file-preview overview cards and graph empty/error states.
    pub const HERO_CARD: f32 = 36.0;
    pub const HERO_EMPTY: f32 = 40.0;
}

/// Construct a [`WeftleafIcon`] with an explicit pixel size (immune to `rem` scaling).
pub fn sized_icon(icon: WeftleafIcon, size_px: f32) -> Icon {
    Icon::new(icon).with_size(px(size_px))
}

/// Square ghost icon button with explicit pixel icon & hit-box sizes.
///
/// `gpui-component`'s `Button::with_size(Size::Size(v))` derives `icon_size = v * 0.75`
/// and defaults the outer hit box to `v`; chaining `.size(px(box_px))` refines the
/// outer box cleanly across normal, hover, selected, and disabled states.
pub fn sized_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
    icon_px: f32,
    box_px: f32,
) -> Button {
    Button::new(id)
        .ghost()
        .with_size(px(icon_px / 0.75))
        .size(px(box_px))
        .icon(icon)
        .tooltip(tooltip)
}

/// Primary ribbon icon button (22px icon in a 36×36 hit box).
pub fn ribbon_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> Button {
    sized_icon_button(
        id,
        icon,
        tooltip,
        icon_size::RIBBON,
        icon_size::RIBBON_BUTTON,
    )
}

/// Standard toolbar icon button (20px icon in a 32×32 hit box).
pub fn toolbar_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> Button {
    sized_icon_button(
        id,
        icon,
        tooltip,
        icon_size::TOOLBAR,
        icon_size::TOOLBAR_BUTTON,
    )
}

/// Compact icon button for secondary headers/footers (18px icon in a 28×28 hit box).
pub fn compact_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> Button {
    sized_icon_button(
        id,
        icon,
        tooltip,
        icon_size::COMPACT,
        icon_size::COMPACT_BUTTON,
    )
}

/// Tight icon button for the bottom status bar (16px icon in a 24×24 hit box).
pub fn status_bar_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> Button {
    sized_icon_button(
        id,
        icon,
        tooltip,
        icon_size::STATUS_BAR,
        icon_size::STATUS_BAR_BUTTON,
    )
}

/// Labeled button whose leading icon uses an explicit pixel size (immune to `rem` scaling),
/// yielding cleanly to the button's built-in loading spinner when `loading` is true.
pub fn labeled_icon_button(
    id: impl Into<ElementId>,
    icon: WeftleafIcon,
    label: impl Into<SharedString>,
    icon_px: f32,
    loading: bool,
) -> Button {
    let label: SharedString = label.into();
    Button::new(id)
        .accessibility_label(label.clone())
        .loading(loading)
        .when(!loading, |b| b.child(sized_icon(icon, icon_px)))
        .child(
            div()
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
}

macro_rules! define_weftleaf_icons {
    ($( $variant:ident => $file:literal ),* $(,)?) => {
        /// Complete catalog of custom-designed Weftleaf UI icons.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum WeftleafIcon {
            $( $variant, )*
        }

        impl WeftleafIcon {
            /// Every custom Weftleaf icon variant.
            #[cfg(test)]
            pub const ALL: &'static [Self] = &[
                $( Self::$variant, )*
            ];

            /// Asset path inside `WeftleafAssets`.
            pub const fn asset_path(self) -> &'static str {
                match self {
                    $( Self::$variant => concat!("weftleaf-icons/", $file), )*
                }
            }

            /// Embedded SVG source bytes.
            pub const fn svg_bytes(self) -> &'static [u8] {
                match self {
                    $( Self::$variant => include_bytes!(concat!("../assets/icons/", $file)), )*
                }
            }

            /// Lookup a custom icon by its SVG file name (e.g. `"search.svg"`).
            pub fn from_file_name(file_name: &str) -> Option<Self> {
                match file_name {
                    $( $file => Some(Self::$variant), )*
                    _ => None,
                }
            }
        }

        impl IconNamed for WeftleafIcon {
            fn path(self) -> SharedString {
                self.asset_path().into()
            }
        }

        const ALL_ASSET_PATHS: &[&str] = &[
            $( concat!("weftleaf-icons/", $file), )*
        ];
    };
}

define_weftleaf_icons! {
    // 1. Navigation & Layout Controls
    PanelLeftClose => "panel-left-close.svg",
    PanelLeftOpen => "panel-left-open.svg",
    PanelRightClose => "panel-right-close.svg",
    PanelRightOpen => "panel-right-open.svg",
    ChevronLeft => "chevron-left.svg",
    ChevronRight => "chevron-right.svg",
    ChevronDown => "chevron-down.svg",
    ChevronsDownUp => "chevrons-down-up.svg",
    ChevronsUpDown => "chevrons-up-down.svg",
    Layers => "layers.svg",
    EllipsisVertical => "ellipsis-vertical.svg",
    Close => "close.svg",

    // 2. Actions & Creation
    Plus => "plus.svg",
    CirclePlus => "circle-plus.svg",
    Minus => "minus.svg",
    Pin => "pin.svg",
    PinOff => "pin-off.svg",
    PenLine => "pen-line.svg",
    SquarePen => "square-pen.svg",
    Bookmark => "bookmark.svg",
    Folder => "folder.svg",
    Folders => "folders.svg",
    FolderOpen => "folder-open.svg",
    FolderPlus => "folder-plus.svg",
    FolderSearch => "folder-search.svg",
    FolderCog => "folder-cog.svg",
    Search => "search.svg",
    RefreshCw => "refresh-cw.svg",
    RotateCw => "rotate-cw.svg",
    RotateCcw => "rotate-ccw.svg",
    History => "history.svg",
    Copy => "copy.svg",
    Clipboard => "clipboard.svg",
    BookmarkOff => "bookmark-off.svg",
    SplitView => "split-view.svg",
    AppWindow => "app-window.svg",
    FolderMove => "folder-move.svg",
    Trash2 => "trash-2.svg",
    ExternalLink => "external-link.svg",
    ArrowUpRight => "arrow-up-right.svg",
    MoveToWindow => "move-to-window.svg",
    SplitHorizontal => "split-horizontal.svg",
    SplitVertical => "split-vertical.svg",
    OpenInNewWindow => "open-in-new-window.svg",

    // 3. Status, Theme, View & Inspector Controls
    Sun => "sun.svg",
    Moon => "moon.svg",
    SunMoon => "sun-moon.svg",
    Check => "check.svg",
    TriangleAlert => "triangle-alert.svg",
    Eye => "eye.svg",
    EyeOff => "eye-off.svg",
    Maximize => "maximize.svg",
    ZoomIn => "zoom-in.svg",
    ZoomOut => "zoom-out.svg",
    Palette => "palette.svg",
    Monitor => "monitor.svg",
    CircleUser => "circle-user.svg",
    Command => "command.svg",
    Settings => "settings.svg",
    Keyboard => "keyboard.svg",
    LocateFixed => "locate-fixed.svg",
    ArrowUpNarrowWide => "arrow-up-narrow-wide.svg",
    ArrowDownWideNarrow => "arrow-down-wide-narrow.svg",

    // 4. Domain & Knowledge Concepts
    Network => "network.svg",
    GitFork => "git-fork.svg",
    GitMerge => "git-merge.svg",
    LayoutDashboard => "layout-dashboard.svg",
    BookOpen => "book-open.svg",
    Code => "code.svg",
    Vault => "vault.svg",
    Tag => "tag.svg",
    Tags => "tags.svg",
    Link => "link.svg",
    LinkIncoming => "link-incoming.svg",
    LinkOutgoing => "link-outgoing.svg",
    Archive => "archive.svg",
    ListOutline => "list-outline.svg",
    SquareTerminal => "square-terminal.svg",

    // 5. Stationery File Type Family
    File => "file.svg",
    FilePlus => "file-plus.svg",
    FileDown => "file-down.svg",
    FileSearch => "file-search.svg",
    FileText => "file-text.svg",
    FileImage => "file-image.svg",
    FileSpreadsheet => "file-spreadsheet.svg",
    FileBraces => "file-braces.svg",
    FileCode => "file-code.svg",
    FileArchive => "file-archive.svg",
    FileMusic => "file-music.svg",
    FileVideoCamera => "file-video-camera.svg",
    Database => "database.svg",

    // 6. Internal Editor / Input Search Controls
    CaseSensitive => "case-sensitive.svg",
    Replace => "replace.svg",
}

/// Asset source serving Weftleaf's bespoke icon set.
///
/// Resolves both `weftleaf-icons/<name>.svg` (used directly by [`WeftleafIcon`])
/// and matching `icons/<name>.svg` paths (used internally by `gpui-component`
/// controls such as `Input`'s clear button and `Editor`'s find/replace bar) so
/// that the entire application shares one unified visual language.
pub struct WeftleafAssets;

impl WeftleafAssets {
    fn resolve_custom_icon(path: &str) -> Option<&'static [u8]> {
        let file_name = path
            .strip_prefix("weftleaf-icons/")
            .or_else(|| path.strip_prefix("icons/"))?;
        WeftleafIcon::from_file_name(file_name).map(WeftleafIcon::svg_bytes)
    }
}

impl AssetSource for WeftleafAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = Self::resolve_custom_icon(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        for &asset_path in ALL_ASSET_PATHS {
            if path.is_empty() || asset_path.starts_with(path) {
                all.push(asset_path.into());
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn all_custom_icons_are_valid_svgs_and_loadable() {
        let mut seen_paths = HashSet::new();
        for &icon in WeftleafIcon::ALL {
            let path = icon.asset_path();
            assert!(seen_paths.insert(path), "duplicate icon asset path: {path}");

            let bytes = WeftleafAssets
                .load(path)
                .expect("asset load should not error")
                .expect("custom icon path must resolve");
            let svg = std::str::from_utf8(&bytes).expect("SVG must be valid UTF-8");
            assert!(svg.starts_with("<svg "), "missing <svg> root in {path}");
            assert!(
                svg.contains("viewBox=\"0 0 24 24\""),
                "missing 24x24 viewBox in {path}"
            );
            assert!(
                svg.trim_end().ends_with("</svg>"),
                "missing </svg> in {path}"
            );
        }
    }

    #[test]
    fn internal_component_icon_paths_override_with_custom_svgs() {
        let overrides = [
            ("icons/close.svg", WeftleafIcon::Close),
            ("icons/case-sensitive.svg", WeftleafIcon::CaseSensitive),
            ("icons/replace.svg", WeftleafIcon::Replace),
            ("icons/chevron-left.svg", WeftleafIcon::ChevronLeft),
            ("icons/chevron-right.svg", WeftleafIcon::ChevronRight),
            ("icons/chevron-down.svg", WeftleafIcon::ChevronDown),
            ("icons/plus.svg", WeftleafIcon::Plus),
            ("icons/minus.svg", WeftleafIcon::Minus),
            ("icons/eye.svg", WeftleafIcon::Eye),
            ("icons/eye-off.svg", WeftleafIcon::EyeOff),
        ];

        for (component_path, expected) in overrides {
            let loaded = WeftleafAssets
                .load(component_path)
                .expect("load should succeed")
                .expect("override should resolve");
            assert_eq!(
                loaded.as_ref(),
                expected.svg_bytes(),
                "expected {component_path} to resolve to custom WeftleafIcon::{expected:?}"
            );
        }
    }

    #[test]
    fn icon_size_scale_is_monotonic_and_fits_button_boxes() {
        const {
            assert!(icon_size::STATUS_BAR >= 16.0);
            assert!(icon_size::STATUS_BAR <= icon_size::BADGE);
            assert!(icon_size::BADGE < icon_size::LIST);
            assert!(icon_size::LIST < icon_size::INLINE);
            assert!(icon_size::INLINE < icon_size::TOOLBAR);
            assert!(icon_size::TOOLBAR < icon_size::RIBBON);
            assert!(icon_size::RIBBON < icon_size::HERO_CARD);
            assert!(icon_size::HERO_CARD < icon_size::HERO_EMPTY);

            assert!(icon_size::RIBBON_BUTTON >= icon_size::RIBBON + 10.0);
            assert!(icon_size::TOOLBAR_BUTTON >= icon_size::TOOLBAR + 10.0);
            assert!(icon_size::COMPACT_BUTTON >= icon_size::COMPACT + 8.0);
            assert!(icon_size::STATUS_BAR_BUTTON >= icon_size::STATUS_BAR + 6.0);
        }
    }
}
