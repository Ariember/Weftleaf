use std::process::ExitCode;
use std::str::FromStr;

use clap::Subcommand;
use weftleaf_core::{
    CaptureQuickNoteRequest, DEFAULT_INBOX_FOLDER, ListInboxNotesRequest, OperationId,
};
use weftleaf_protocol::ProfilePaths;

use crate::{connect_cli, print_json_result, resolve_vault_arg};

#[derive(Debug, Subcommand)]
pub(crate) enum InboxCommands {
    /// Capture an offline fleeting-thought note (with optional URL, tags, and lossless attachments) via weftleafd.
    Capture {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Fleeting-thought text body.
        #[arg(long, default_value = "")]
        text: String,
        /// Optional explicit note title (derived from text/timestamp when omitted).
        #[arg(long)]
        title: Option<String>,
        /// Target inbox folder relative to vault root (default: `Inbox`).
        #[arg(long, default_value = DEFAULT_INBOX_FOLDER)]
        folder: String,
        /// Optional source URL.
        #[arg(long)]
        url: Option<String>,
        /// Optional tags (repeatable, e.g. `--tag idea --tag reading`).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Optional local file paths to attach losslessly into `<folder>/assets/` (repeatable).
        #[arg(long = "attach")]
        attachments: Vec<String>,
        /// Optional caller-supplied OperationId UUID for idempotent retry.
        #[arg(long)]
        operation_id: Option<String>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List recent fleeting-thought notes inside the vault's inbox folder.
    List {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Target inbox folder relative to vault root (default: `Inbox`).
        #[arg(long)]
        folder: Option<String>,
        /// Maximum entries to return (default 50, max 200).
        #[arg(long)]
        limit: Option<usize>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
}

pub(crate) async fn run_inbox_cmd(profile: &ProfilePaths, action: InboxCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };

    match action {
        InboxCommands::Capture {
            vault,
            text,
            title,
            folder,
            url,
            tags,
            attachments,
            operation_id,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let op_id = match operation_id {
                Some(raw) => match OperationId::from_str(raw.trim()) {
                    Ok(id) => id,
                    Err(err) => {
                        eprintln!("error: invalid --operation-id UUID: {err}");
                        return ExitCode::FAILURE;
                    }
                },
                None => OperationId::new(),
            };
            let req = CaptureQuickNoteRequest {
                vault_id,
                inbox_folder: folder,
                title,
                text,
                source_url: url,
                tags,
                attachment_paths: attachments,
                inline_images: Vec::new(),
                operation_id: op_id,
            };
            match client.capture_quick_note(req).await {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("Captured fleeting note: {}", resp.document.relative_path);
                    println!("  source_id:   {}", resp.document.source_id);
                    println!("  revision:    {}", resp.document.revision);
                    println!("  attachments: {}", resp.imported_attachments.len());
                    println!("  replayed:    {}", resp.replayed);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        InboxCommands::List {
            vault,
            folder,
            limit,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let req = ListInboxNotesRequest {
                vault_id,
                inbox_folder: folder,
                limit,
            };
            match client.list_inbox_notes(req).await {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "Inbox `{}` ({} / {} notes):",
                        resp.inbox_folder,
                        resp.notes.len(),
                        resp.total_count
                    );
                    for note in &resp.notes {
                        println!(
                            "  - {}  [{}]  ({} attachments)",
                            note.title, note.relative_path, note.attachment_count
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
