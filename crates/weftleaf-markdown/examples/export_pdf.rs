//! Standalone CLI utility for rendering any Markdown file to PDF via `weftleaf-markdown::pdf`.
//!
//! Usage:
//!   cargo run --locked -p weftleaf-markdown --example export_pdf -- <input.md> <output.pdf> [--dark] [--continuous]

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use weftleaf_markdown::{
    MarkdownDocument, MarkdownTheme, PdfExportOptions, PdfPageSize, export_markdown_to_pdf,
};
use weftleaf_pdf::{DocumentMetadata, FontBook};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("Usage: export_pdf <input.md> <output.pdf> [--dark] [--continuous]");
        std::process::exit(2);
    }

    let input = PathBuf::from(&args[0]);
    let output = PathBuf::from(&args[1]);
    let dark = args.iter().any(|a| a == "--dark");
    let continuous = args.iter().any(|a| a == "--continuous");

    let source = std::fs::read_to_string(&input)?;
    let doc = MarkdownDocument::parse(&source);
    let theme = if dark {
        MarkdownTheme::dark()
    } else {
        MarkdownTheme::light()
    };

    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Weftleaf Note")
        .to_string();

    let options = PdfExportOptions {
        page_size: if continuous {
            PdfPageSize::Continuous
        } else {
            PdfPageSize::A4
        },
        document_title: Some(stem.clone()),
        metadata: DocumentMetadata {
            title: stem,
            creator: "Weftleaf".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };

    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    let fonts = FontBook::system()?;
    let file = File::create(&output)?;
    let mut writer = BufWriter::new(file);
    let summary = export_markdown_to_pdf(&doc, &theme, &options, &fonts, &mut writer)?;
    let size = Path::new(&output).metadata()?.len();
    println!(
        "Exported {} ({} bytes): {} pages, {} outlines, {} links, {} images",
        output.display(),
        size,
        summary.page_count,
        summary.outline_count,
        summary.link_count,
        summary.image_count
    );
    Ok(())
}
