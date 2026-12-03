use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use weftleaf_core::DiagnosticsReport;
use weftleaf_protocol::{
    ClientKind, PROTOCOL_MAJOR_VERSION, ProfilePaths, ensure_daemon, try_connect_existing,
};

#[derive(Debug, Parser)]
#[command(name = "weftleaf-cli", version, about = "Weftleaf command-line client")]
struct Cli {
    /// Isolated profile directory matching weftleafd and weftleaf.
    #[arg(long, global = true)]
    profile_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Query live daemon status over local IPC (starts weftleafd if needed).
    Status {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Emit controlled diagnostic information about platform, profile, and daemon connectivity.
    Diagnostics {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
        /// Do not auto-start the daemon if it is currently stopped.
        #[arg(long)]
        no_start: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let profile = match ProfilePaths::resolve(cli.profile_dir.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    rt.block_on(async move {
        match cli.command {
            Commands::Status { json } => run_status(&profile, json).await,
            Commands::Diagnostics { json, no_start } => {
                run_diagnostics(&profile, json, no_start).await
            }
        }
    })
}

async fn run_status(profile: &ProfilePaths, json: bool) -> ExitCode {
    let mut connected = match ensure_daemon(
        profile,
        ClientKind::Cli,
        env!("CARGO_PKG_VERSION"),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    match connected.client.get_status().await {
        Ok(status) => {
            if json {
                match serde_json::to_string_pretty(&status) {
                    Ok(out) => println!("{out}"),
                    Err(err) => {
                        eprintln!("error: failed to format status JSON: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!("Weftleaf Daemon Status");
                println!("  version:            {}", status.version);
                println!("  protocol_version:   {}", status.protocol_version);
                println!("  instance_id:        {}", status.daemon_instance_id);
                println!("  pid:                {}", status.pid);
                println!("  uptime_secs:        {}", status.uptime_secs);
                println!("  active_clients:     {}", status.active_clients);
                println!("  pending_operations: {}", status.pending_operations);
                println!("  idle_shutdown_secs: {}", status.idle_shutdown_secs);
                println!("  index_state:        {}", status.index_state);
                println!("  profile_dir:        {}", status.profile_dir);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_diagnostics(profile: &ProfilePaths, json: bool, no_start: bool) -> ExitCode {
    let mut warnings = Vec::new();
    let conn_result = if no_start {
        try_connect_existing(profile, ClientKind::Cli, env!("CARGO_PKG_VERSION")).await
    } else {
        ensure_daemon(
            profile,
            ClientKind::Cli,
            env!("CARGO_PKG_VERSION"),
            Duration::from_secs(5),
        )
        .await
        .map(Some)
    };

    let report = match conn_result {
        Ok(Some(mut connected)) => match connected.client.get_diagnostics().await {
            Ok(diag) => diag,
            Err(err) => {
                warnings.push(format!("daemon diagnostics request failed: {err}"));
                offline_diagnostics(profile, warnings)
            }
        },
        Ok(None) => {
            warnings.push("daemon is not running (--no-start specified)".to_string());
            offline_diagnostics(profile, warnings)
        }
        Err(err) => {
            warnings.push(format!("unable to connect to daemon: {err}"));
            offline_diagnostics(profile, warnings)
        }
    };

    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(out) => println!("{out}"),
            Err(err) => {
                eprintln!("error: failed to format diagnostics JSON: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("Weftleaf Diagnostics");
        println!("  app_version:      {}", report.app_version);
        println!("  protocol_version: {}", report.protocol_version);
        println!("  platform:         {}/{}", report.platform, report.arch);
        println!("  profile_dir:      {}", report.profile_dir);
        println!("  pipe_name:        {}", report.pipe_name);
        println!("  daemon_connected: {}", report.daemon_connected);
        if let Some(status) = &report.daemon_status {
            println!("  daemon_pid:       {}", status.pid);
            println!("  daemon_instance:  {}", status.daemon_instance_id);
            println!("  index_state:      {}", status.index_state);
        }
        for w in &report.recoverable_warnings {
            println!("  warning:          {w}");
        }
    }

    ExitCode::SUCCESS
}

fn offline_diagnostics(profile: &ProfilePaths, warnings: Vec<String>) -> DiagnosticsReport {
    DiagnosticsReport {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_MAJOR_VERSION,
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        profile_dir: profile.profile_dir.to_string_lossy().into_owned(),
        pipe_name: profile.pipe_name.clone(),
        daemon_connected: false,
        daemon_status: None,
        state_db_schema_version: None,
        index_db_schema_version: None,
        index_generation: None,
        index_state: None,
        recoverable_warnings: warnings,
    }
}
