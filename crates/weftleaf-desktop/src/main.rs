#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod editor_adapter;
mod file_preview_view;
mod graph_sim;
mod graph_view;
mod overlays;
mod preview;
mod service_client;
mod theme;
mod view_models;
mod views;

use std::borrow::Cow;
use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use gpui_kit::{
    AppContext as _, AssetSource, Bounds, SharedString, TitlebarOptions, WindowBounds,
    WindowOptions, px, size,
};
use tracing::error;
use weftleaf_protocol::ProfilePaths;

use crate::service_client::ServiceClientHandle;
use crate::theme::ThemePreference;
use crate::view_models::ViewMode;
use crate::views::{StartupOptions, WeftleafApp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliViewMode {
    Source,
    Split,
    Preview,
    Graph,
}

impl From<CliViewMode> for ViewMode {
    fn from(value: CliViewMode) -> Self {
        match value {
            CliViewMode::Source => Self::Source,
            CliViewMode::Split => Self::Split,
            CliViewMode::Preview => Self::Preview,
            CliViewMode::Graph => Self::Source,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliTheme {
    System,
    Light,
    Dark,
}

impl From<CliTheme> for ThemePreference {
    fn from(value: CliTheme) -> Self {
        match value {
            CliTheme::System => Self::System,
            CliTheme::Light => Self::Light,
            CliTheme::Dark => Self::Dark,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "weftleaf",
    version,
    about = "Weftleaf local Markdown & AI context workbench"
)]
struct Args {
    /// Isolated profile directory matching weftleafd and weftleaf-cli.
    #[arg(long)]
    profile_dir: Option<PathBuf>,

    /// Optional local Markdown vault directory to open on startup.
    #[arg(long)]
    vault: Option<PathBuf>,

    /// Optional vault-relative Markdown file to open immediately on startup.
    #[arg(long)]
    file: Option<String>,

    /// Optional initial workspace view mode (source, split, preview, graph).
    #[arg(long, value_enum)]
    mode: Option<CliViewMode>,

    /// Optional session-only theme override (system, light, dark).
    #[arg(long, value_enum)]
    theme: Option<CliTheme>,

    /// Open the right outline/backlinks inspector panel on startup.
    #[arg(long)]
    inspector: bool,
}

// Icons beyond GPUI Kit's default component bundle, embedded selectively so
// the binary does not carry the whole Lucide catalog.
gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        SquarePen,
        FolderPlus,
        ChevronsDownUp,
        LocateFixed,
        Tag,
        ArrowUpNarrowWide,
        ArrowDownWideNarrow,
        Database,
        FileArchive,
        FileBraces,
        FileCode,
        FileImage,
        FileMusic,
        FileSpreadsheet,
        FileVideoCamera,
        FolderSearch,
        Image,
        Table,
        ZoomIn,
        ZoomOut,
        Tags,
        FilePlus,
        FileSearch,
        GitFork,
        Folders,
    ]
);

/// Default component icons plus the few extra icons the UI uses.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(ExtraIcons.list(path)?);
        Ok(all)
    }
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init();

    let args = Args::parse();
    let profile = match ProfilePaths::resolve(args.profile_dir.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            error!(error = %err, "failed to resolve profile directory");
            eprintln!("weftleaf: failed to resolve profile directory: {err}");
            std::process::exit(1);
        }
    };

    let service_client = match ServiceClientHandle::spawn(profile) {
        Ok(handle) => handle,
        Err(err) => {
            error!(error = %err, "failed to start background IPC worker");
            eprintln!("weftleaf: failed to start background IPC worker: {err}");
            std::process::exit(1);
        }
    };

    let open_graph = matches!(args.mode, Some(CliViewMode::Graph));
    let startup_options = StartupOptions {
        vault: args.vault.map(|p| p.to_string_lossy().into_owned()),
        file: args
            .file
            .map(|f| f.trim().replace('\\', "/"))
            .filter(|f| !f.is_empty()),
        mode: args
            .mode
            .filter(|m| !matches!(m, CliViewMode::Graph))
            .map(Into::into),
        open_graph,
        theme_override: args.theme.map(Into::into),
        inspector_open: args.inspector,
    };

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("zh-CN");
            commands::register_keybindings(cx);
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1220.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Weftleaf · 笺织".into()),
                    ..Default::default()
                }),
                focus: true,
                show: true,
                ..Default::default()
            };

            let client_for_window = service_client.clone();
            let startup_for_window = startup_options.clone();
            if let Err(err) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| WeftleafApp::new(client_for_window, startup_for_window, window, cx))
            }) {
                error!(error = ?err, "failed to open Weftleaf main window");
                service_client.shutdown();
                cx.quit();
            }
        });
}
