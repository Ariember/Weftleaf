//! Bespoke Weftleaf icon system ("笺织 · Line-Duotone").
//!
//! Every icon used across the Weftleaf desktop UI — including internal
//! `gpui-component` input/editor search icons — is served from the handcrafted
//! SVG assets in `assets/icons/`, ensuring a cohesive 24×24 optical grid,
//! refined 1.65px calligraphic stroke weight, and subtle ink-wash duotone depth
//! that adapts automatically to light/dark themes and semantic accent colors.

use std::borrow::Cow;

use gpui_kit::component::IconNamed;
use gpui_kit::{AssetSource, SharedString};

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
    Close => "close.svg",

    // 2. Actions & Creation
    Plus => "plus.svg",
    Minus => "minus.svg",
    SquarePen => "square-pen.svg",
    Folder => "folder.svg",
    Folders => "folders.svg",
    FolderOpen => "folder-open.svg",
    FolderPlus => "folder-plus.svg",
    FolderSearch => "folder-search.svg",
    Search => "search.svg",
    RefreshCw => "refresh-cw.svg",
    RotateCw => "rotate-cw.svg",
    Copy => "copy.svg",
    ExternalLink => "external-link.svg",

    // 3. Status, Theme, View & Inspector Controls
    Sun => "sun.svg",
    Moon => "moon.svg",
    Check => "check.svg",
    TriangleAlert => "triangle-alert.svg",
    Eye => "eye.svg",
    EyeOff => "eye-off.svg",
    Maximize => "maximize.svg",
    ZoomIn => "zoom-in.svg",
    ZoomOut => "zoom-out.svg",
    Palette => "palette.svg",
    Settings => "settings.svg",
    Keyboard => "keyboard.svg",
    LocateFixed => "locate-fixed.svg",
    ArrowUpNarrowWide => "arrow-up-narrow-wide.svg",
    ArrowDownWideNarrow => "arrow-down-wide-narrow.svg",

    // 4. Domain & Knowledge Concepts
    Network => "network.svg",
    GitFork => "git-fork.svg",
    BookOpen => "book-open.svg",
    Tag => "tag.svg",
    Tags => "tags.svg",
    SquareTerminal => "square-terminal.svg",

    // 5. Stationery File Type Family
    File => "file.svg",
    FilePlus => "file-plus.svg",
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
}
