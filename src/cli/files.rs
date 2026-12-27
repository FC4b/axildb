//! `axil files`: what the documents of a person say.

use std::fmt::Write;
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use axildb::files::{self, Content, Document, Limits, Place};
use clap::Subcommand;

use crate::Output;

#[derive(Subcommand)]
pub(crate) enum FilesCommand {
    /// Show what Axil reads in a document: PDF, Word, Excel, PowerPoint,
    /// OpenDocument, HTML, CSV, Markdown or text.
    ///
    /// Every piece comes with its page, slide, sheet or line. What couldn't be
    /// read, as a page that is only a picture, is under `warnings`. Nothing is
    /// stored.
    Read {
        file: PathBuf,
        /// Plain text to look through, in place of JSON.
        #[arg(long)]
        text: bool,
    },
}

pub(crate) fn run(command: FilesCommand, out: &Output) -> Result<()> {
    match command {
        FilesCommand::Read { file, text } => {
            let document = files::read(&file, &Limits::default())
                .map_err(|e| anyhow!("{} can't be read: {e}", file.display()))?;
            if text {
                for warning in &document.warnings {
                    out.status(&format!("warning: {warning}"));
                }
                outln!("{}", as_text(&document));
            } else {
                out.print(&serde_json::to_value(&document)?);
            }
        }
    }
    Ok(())
}

/// The document for a person to look through: a line for each new place, then
/// what is there.
fn as_text(document: &Document) -> String {
    let mut text = String::new();
    let mut here = None;
    for block in &document.blocks {
        // Lines differ from block to block; naming each would drown the text.
        if block.place != here && !matches!(block.place, Some(Place::Line(_))) {
            let _ = match &block.place {
                Some(Place::Page(n)) => writeln!(text, "== page {n} =="),
                Some(Place::Slide(n)) => writeln!(text, "== slide {n} =="),
                Some(Place::Sheet(name)) => writeln!(text, "== sheet {name} =="),
                Some(Place::Line(_)) | None => writeln!(text, "=="),
            };
            here.clone_from(&block.place);
        }
        let _ = match &block.content {
            Content::Heading { level, text: head } => {
                writeln!(text, "{} {head}\n", "#".repeat((*level).into()))
            }
            Content::Text(body) => writeln!(text, "{body}\n"),
            Content::Table(table) => {
                for row in &table.rows {
                    let _ = writeln!(text, "{:>5} | {}", row.number, row.cells.join(" | "));
                }
                writeln!(text)
            }
        };
    }
    text.truncate(text.trim_end().len());
    text
}
