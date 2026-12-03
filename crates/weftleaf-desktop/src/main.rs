mod editor_adapter;
mod service_client;
mod theme;
mod views;

use std::path::PathBuf;

use clap::Parser;
use gpui_kit::{AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use tracing::error;
use weftleaf_protocol::ProfilePaths;

use crate::service_client::ServiceClientHandle;
use crate::views::WeftleafApp;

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

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("zh-CN");

            let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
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
            if let Err(err) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| WeftleafApp::new(client_for_window, window, cx))
            }) {
                error!(error = ?err, "failed to open Weftleaf main window");
                service_client.shutdown();
                cx.quit();
            }
        });
}
