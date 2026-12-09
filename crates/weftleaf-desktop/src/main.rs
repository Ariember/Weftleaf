#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai_bindings_ui;
mod backup_ui;
mod canvas_state;
mod canvas_view;
mod commands;
mod doc_ops;
mod editor_adapter;
mod file_preview_view;
mod graph_sim;
mod graph_view;
mod icons;
mod image_paste;
mod inbox_ui;
mod inline_edit;
mod memory_ui;
mod outline;
mod overlays;
mod pdf_export;
mod preview;
mod remote_image;
mod service_client;
mod settings_panel;
mod sidebar_import;
mod split_panes;
mod split_panes_ui;
mod sync_ui;
mod tabs;
mod tabs_ui;
mod theme;
mod ui;
mod updater;
mod vault_manager;
mod view_models;
mod views;

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use gpui_kit::{AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use tracing::{error, warn};
use weftleaf_markdown::MermaidDisplayMode;
use weftleaf_protocol::ProfilePaths;

use crate::icons::WeftleafAssets;
use crate::service_client::ServiceClientHandle;
use crate::theme::ThemePreference;
use crate::view_models::ViewMode;
use crate::views::{StartupOptions, WeftleafApp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliViewMode {
    Reading,
    Source,
    Preview,
    Graph,
    /// Legacy alias kept hidden from `--help` so existing scripts/commands using
    /// `--mode split` still launch smoothly after single-view toggle replaced split mode.
    #[value(hide = true)]
    Split,
}

impl From<CliViewMode> for ViewMode {
    fn from(value: CliViewMode) -> Self {
        match value {
            CliViewMode::Reading => Self::Reading,
            CliViewMode::Source => Self::Source,
            CliViewMode::Preview | CliViewMode::Split => Self::Preview,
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

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMermaidMode {
    Diagram,
    Source,
}

impl From<CliMermaidMode> for MermaidDisplayMode {
    fn from(value: CliMermaidMode) -> Self {
        match value {
            CliMermaidMode::Diagram => Self::Diagram,
            CliMermaidMode::Source => Self::Source,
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

    /// Optional vault-relative files to open immediately on startup (repeatable for multiple tabs).
    #[arg(long)]
    file: Vec<String>,

    /// Optional initial workspace view mode (source, preview, graph).
    #[arg(long, value_enum)]
    mode: Option<CliViewMode>,

    /// Optional session-only theme override (system, light, dark).
    #[arg(long, value_enum)]
    theme: Option<CliTheme>,

    /// Open the right outline preview sidebar on startup.
    #[arg(long)]
    inspector: bool,

    /// Optional initial Mermaid preview display mode (diagram, source).
    #[arg(long, value_enum)]
    mermaid_mode: Option<CliMermaidMode>,

    /// Open the settings management panel immediately on startup.
    #[arg(long)]
    settings: bool,

    /// Open the offline fleeting-thought inbox overlay immediately on startup.
    #[arg(long)]
    quick_capture: bool,

    /// Do not activate Windows system tray resident mode on the background daemon.
    #[arg(long)]
    no_tray: bool,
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
    if matches!(args.mode, Some(CliViewMode::Split)) {
        warn!(
            "legacy '--mode split' has been removed; falling back to '--mode preview' (press Ctrl+Shift+V to toggle source/preview)"
        );
    }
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
        files: args
            .file
            .into_iter()
            .map(|f| f.trim().replace('\\', "/"))
            .filter(|f| !f.is_empty())
            .collect(),
        mode: args
            .mode
            .filter(|m| !matches!(m, CliViewMode::Graph))
            .map(Into::into),
        open_graph,
        theme_override: args.theme.map(Into::into),
        inspector_open: args.inspector,
        mermaid_mode: args.mermaid_mode.map(Into::into),
        open_settings: args.settings,
        open_quick_capture: args.quick_capture,
        no_tray: args.no_tray,
        is_popout: false,
        open_empty_tab: false,
    };

    // Connect to the daemon while GPUI initializes the graphics device.
    let initial_status = service_client.request_status(0);
    gpui_kit::application()
        .with_assets(WeftleafAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("zh-CN");
            commands::init_keybindings(cx);
            let client_for_close = service_client.clone();
            cx.on_window_closed(move |cx, _window_id| {
                if cx.windows().is_empty() {
                    client_for_close.shutdown();
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1220.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(680.0), px(460.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Weftleaf · 笺织".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(gpui_kit::point(px(9.0), px(13.0))),
                }),
                focus: true,
                show: true,
                ..Default::default()
            };

            let client_for_window = service_client.clone();
            let startup_for_window = startup_options.clone();
            if let Err(err) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    WeftleafApp::new(
                        client_for_window,
                        initial_status,
                        startup_for_window,
                        window,
                        cx,
                    )
                })
            }) {
                error!(error = ?err, "failed to open Weftleaf main window");
                service_client.shutdown();
                cx.quit();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_accepts_the_resolved_profile_directory() {
        for original in [None, Some(std::path::Path::new("profile 空格 '& $()"))] {
            let profile = ProfilePaths::resolve(original).unwrap();
            let args = Args::try_parse_from([
                std::ffi::OsStr::new("weftleaf"),
                std::ffi::OsStr::new("--profile-dir"),
                profile.profile_dir.as_os_str(),
            ])
            .unwrap();
            let restarted = ProfilePaths::resolve(args.profile_dir.as_deref()).unwrap();
            assert_eq!(restarted.profile_dir, profile.profile_dir);
            assert_eq!(restarted.pipe_name, profile.pipe_name);
        }
    }

    #[test]
    fn legacy_split_mode_falls_back_to_preview_and_stays_hidden_in_help() {
        use clap::CommandFactory as _;

        let reading_args = Args::try_parse_from(["weftleaf", "--mode", "reading"]).unwrap();
        assert_eq!(reading_args.mode, Some(CliViewMode::Reading));
        assert_eq!(
            ViewMode::from(reading_args.mode.unwrap()),
            ViewMode::Reading
        );

        let args = Args::try_parse_from(["weftleaf", "--mode", "split"]).unwrap();
        assert_eq!(args.mode, Some(CliViewMode::Split));
        assert_eq!(ViewMode::from(args.mode.unwrap()), ViewMode::Preview);

        let mode_arg = Args::command()
            .get_arguments()
            .find(|arg| arg.get_id() == "mode")
            .cloned()
            .expect("--mode argument should exist");
        let visible_values: Vec<String> = mode_arg
            .get_possible_values()
            .into_iter()
            .filter(|v| !v.is_hide_set())
            .map(|v| v.get_name().to_string())
            .collect();
        assert_eq!(
            visible_values,
            vec!["reading", "source", "preview", "graph"]
        );
    }
}
