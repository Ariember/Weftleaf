use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use qrcode::QrCode;
use qrcode::render::unicode;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use weftleaf_server::backup::{backup_server, restore_server};
use weftleaf_server::{AppState, BlobStore, LocalBlobStore, ServerDb, build_router};
use weftleaf_sync::{PAIRING_QR_VERSION, PairingQrPayload};

#[derive(Debug, Parser)]
#[command(
    name = "weftleaf-server",
    version,
    about = "Weftleaf Sync Protocol v1 single-container self-hosted sync server"
)]
struct Cli {
    /// Persistent data directory (Docker single volume `/data`; falls back to `WEFTLEAF_DATA_DIR`).
    #[arg(long)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the HTTP/SSE sync server.
    Serve {
        /// Bind address (default `WEFTLEAF_LISTEN` or `127.0.0.1:8787`; place behind Caddy/Nginx/Tailscale for TLS).
        #[arg(long)]
        listen: Option<String>,
    },
    /// Manage synced vaults on this server.
    Vault {
        #[command(subcommand)]
        action: VaultAction,
    },
    /// Generate a one-time pairing code (and optional terminal QR code) for a vault.
    Pair {
        /// Vault ID or display name (creates a default vault if none exists when `--create-if-missing` is set).
        #[arg(long)]
        vault: String,
        /// Expiry duration (e.g., `10m`, `600s`, `1h`).
        #[arg(long, default_value = "10m")]
        ttl: String,
        /// Public HTTPS URL advertised in the pairing QR payload (falls back to `WEFTLEAF_PUBLIC_URL`).
        #[arg(long)]
        public_url: Option<String>,
        /// Render a terminal Unicode QR code for Android CameraX scanning.
        #[arg(long)]
        qr: bool,
        /// Create the vault automatically if no vault matches `--vault`.
        #[arg(long)]
        create_if_missing: bool,
    },
    /// List or revoke paired devices.
    Device {
        #[command(subcommand)]
        action: DeviceAction,
    },
    /// Run two-phase safe blob garbage collection.
    Gc {
        /// Grace window in seconds after marking unreachable blobs (default 72h = 259200s).
        #[arg(long, default_value_t = 259_200)]
        grace_secs: u64,
        /// Only execute phase 1 (mark) without sweeping files.
        #[arg(long)]
        mark_only: bool,
    },
    /// Create an online consistent backup (SQLite Online Backup API + server.key + active blobs).
    Backup {
        #[arg(long)]
        out: PathBuf,
    },
    /// Restore `/data` from a backup directory, verify blob BLAKE3 integrity, and rotate all vault epochs.
    Restore {
        #[arg(long)]
        from: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum VaultAction {
    Create {
        #[arg(long)]
        name: String,
    },
    List,
}

#[derive(Debug, Subcommand)]
enum DeviceAction {
    List,
    Revoke {
        #[arg(long)]
        device_id: String,
    },
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    if let Err(err) = run(cli).await {
        error!("weftleaf-server error: {err}");
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = cli.data_dir.unwrap_or_else(|| {
        std::env::var("WEFTLEAF_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/data"))
    });
    match cli.command {
        Commands::Serve { listen } => {
            let listen = listen
                .or_else(|| std::env::var("WEFTLEAF_LISTEN").ok())
                .unwrap_or_else(|| "127.0.0.1:8787".to_string());
            let db = Arc::new(ServerDb::open(&data_dir)?);
            let blobs: Arc<dyn BlobStore> = Arc::new(LocalBlobStore::new(&data_dir)?);
            let state = AppState::new(Arc::clone(&db), blobs);
            let shutdown_state = state.clone();
            let app = build_router(state);

            let addr: SocketAddr = listen.parse()?;
            info!(
                server_id = db.server_id(),
                data_dir = %data_dir.display(),
                listen = %addr,
                "starting weftleaf-server (Sync Protocol v1)"
            );
            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    shutdown_signal().await;
                    shutdown_state.close_event_channels();
                })
                .await?;
        }
        Commands::Vault { action } => {
            let db = ServerDb::open(&data_dir)?;
            match action {
                VaultAction::Create { name } => {
                    let v = db.create_vault(&name)?;
                    println!(
                        "Created vault `{}` (id={}, epoch={}, enc_mode={})",
                        v.display_name, v.vault_id, v.vault_epoch, v.enc_mode
                    );
                }
                VaultAction::List => {
                    for v in db.list_vaults()? {
                        println!(
                            "{}  name=\"{}\"  epoch={}  cursor={}  enc_mode={}",
                            v.vault_id, v.display_name, v.vault_epoch, v.latest_cursor, v.enc_mode
                        );
                    }
                }
            }
        }
        Commands::Pair {
            vault,
            ttl,
            public_url,
            qr,
            create_if_missing,
        } => {
            let public_url = public_url
                .or_else(|| std::env::var("WEFTLEAF_PUBLIC_URL").ok())
                .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
            let db = ServerDb::open(&data_dir)?;
            let vault_info = match db.find_vault_by_id_or_name(&vault) {
                Ok(v) => v,
                Err(_) if create_if_missing => db.create_vault(&vault)?,
                Err(err) => return Err(Box::new(err)),
            };
            let ttl_secs = parse_ttl_secs(&ttl)?;
            let pair = db.create_pairing_code(vec![vault_info.vault_id], ttl_secs)?;
            let payload = PairingQrPayload {
                v: PAIRING_QR_VERSION,
                server_url: public_url.trim_end_matches('/').to_string(),
                server_id: pair.server_id.clone(),
                code: pair.code.clone(),
            };
            let payload_json = serde_json::to_string(&payload)?;
            println!(
                "Vault:      {} ({})",
                vault_info.display_name, vault_info.vault_id
            );
            println!("Server ID:  {}", pair.server_id);
            println!("Server URL: {}", payload.server_url);
            println!("Pair Code:  {}", pair.code);
            println!("Expires ms: {}", pair.expires_at_ms);
            println!("JSON:       {payload_json}");
            if qr {
                let code = QrCode::new(payload_json.as_bytes())
                    .map_err(|err| format!("failed to render pairing QR code: {err:?}"))?;
                let rendered = code
                    .render::<unicode::Dense1x2>()
                    .dark_color(unicode::Dense1x2::Light)
                    .light_color(unicode::Dense1x2::Dark)
                    .build();
                println!("\n{rendered}");
            }
        }
        Commands::Device { action } => {
            let db = ServerDb::open(&data_dir)?;
            match action {
                DeviceAction::List => {
                    for d in db.list_devices()? {
                        let status = if d.revoked_at_ms.is_some() {
                            "revoked"
                        } else {
                            "active"
                        };
                        println!(
                            "{}  name=\"{}\"  status={}  vaults={}",
                            d.device_id,
                            d.device_name,
                            status,
                            d.vault_ids.len()
                        );
                    }
                }
                DeviceAction::Revoke { device_id } => {
                    db.revoke_device(&device_id)?;
                    println!("Revoked device `{device_id}`.");
                }
            }
        }
        Commands::Gc {
            grace_secs,
            mark_only,
        } => {
            let db = ServerDb::open(&data_dir)?;
            let blobs = LocalBlobStore::new(&data_dir)?;
            let report = db.run_two_phase_gc(grace_secs, mark_only)?;
            for (vid, bid) in &report.quarantined_blobs {
                blobs.delete_blob(*vid, bid)?;
            }
            println!(
                "GC complete: marked={}, unmarked={}, deleted={}",
                report.marked_count,
                report.unmarked_count,
                report.quarantined_blobs.len()
            );
        }
        Commands::Backup { out } => {
            let manifest = backup_server(&data_dir, &out)?;
            println!(
                "Backup created at {} (server_id={}, vaults={}, blobs={})",
                out.display(),
                manifest.server_id,
                manifest.vault_count,
                manifest.blob_count
            );
        }
        Commands::Restore { from } => {
            let report = restore_server(&from, &data_dir)?;
            println!(
                "Restore complete: verified_objects={}, vaults_epoch_rotated={}",
                report.verified_active_objects, report.vaults_rotated
            );
        }
    }
    Ok(())
}

fn parse_ttl_secs(raw: &str) -> Result<u64, Box<dyn std::error::Error>> {
    let s = raw.trim();
    if let Some(m) = s.strip_suffix('m') {
        Ok(m.parse::<u64>()? * 60)
    } else if let Some(h) = s.strip_suffix('h') {
        Ok(h.parse::<u64>()? * 3600)
    } else if let Some(sec) = s.strip_suffix('s') {
        Ok(sec.parse::<u64>()?)
    } else {
        Ok(s.parse::<u64>()?)
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("received shutdown signal");
}
