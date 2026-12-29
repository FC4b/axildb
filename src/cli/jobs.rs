//! `axil jobs`: what Axil can't do alone, for the AI a person works with. So
//! far this is reading the pictures in PDFs.

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result};
use axildb::bundle::{document_embedder, has_document_model};
use axildb::files::{Library, TASK};
use clap::Subcommand;
use serde_json::{json, to_value};

use crate::files::NAMED;
use crate::Output;

/// Tokens a full page takes: its picture, the text that is written, and the
/// commands. An agent with Claude Opus 5.6 took some 46,000 for 9 pages. A part
/// of a page takes less.
const TOKENS: usize = 5_000;

const BEFORE: &str = "Start only if the user asks for it. Each picture is sent to the company \
    whose AI reads it, and costs tokens: estimated at 5,000 for a full page, less for a part of \
    one.";

const THEN: &str = "`axil jobs done ID --from FILE` stores the text you wrote to FILE (UTF-8); \
    without --from it is read from stdin. Add --unsure if you doubt something you wrote. The \
    same command again replaces the text. `axil jobs skip ID...` is for pictures with nothing to \
    read. Then `axil jobs next` gives the following ones.";

#[derive(Subcommand)]
pub(crate) enum JobsCommand {
    /// Show the next pictures to read, and what to do with them.
    ///
    /// Each is a file to look at. The same ones come again until they are done
    /// or skipped.
    Next {
        /// Only of files with this in their path.
        #[arg(long)]
        file: Option<String>,
        /// This page of the file, also if it was read before.
        #[arg(long, requires = "file")]
        page: Option<u32>,
        /// The most pictures, up to 20.
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
    /// Store the text that was read in a picture.
    ///
    /// A text that was stored for this picture before is replaced.
    Done {
        /// The id of the picture, from `axil jobs next`.
        id: String,
        /// The file with the text, in place of stdin.
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
        /// A number, a name or a word in it may be wrong. Every hit in it will
        /// say so.
        #[arg(long)]
        unsure: bool,
    },
    /// Leave out pictures that have nothing to read, as photos.
    Skip {
        /// The ids of the pictures, from `axil jobs next`.
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

/// Run `command`, or without one say what waits: in all files, or in those with
/// `file` in their path.
pub(crate) fn run(
    library: &Library,
    file: Option<String>,
    command: Option<JobsCommand>,
    out: &Output,
) -> Result<()> {
    let answer = match command {
        None => {
            let waiting = library.jobs(file.as_deref())?;
            let named = waiting.files.iter().take(NAMED).collect::<Vec<_>>();
            let mut answer = json!({ "waiting": waiting.waiting, "files": named });
            if waiting.files.len() > NAMED {
                answer["more_files"] = json!(waiting.files.len() - NAMED);
            }
            if waiting.waiting > 0 {
                answer["estimated_tokens"] = json!(waiting.waiting * TOKENS);
                answer["before"] = json!(BEFORE);
                answer["start"] = json!("axil jobs next [--file <part of the path>]");
            }
            answer
        }
        Some(JobsCommand::Next { file, page, limit }) => {
            let lot = match (&file, page) {
                (Some(file), Some(page)) => library.show_page(file, page)?,
                _ => library.next_jobs(file.as_deref(), limit)?,
            };
            let mut answer = to_value(&lot)?;
            if !lot.jobs.is_empty() {
                answer["task"] = json!(TASK);
                answer["then"] = json!(THEN);
            }
            answer
        }
        Some(JobsCommand::Done { id, from, unsure }) => {
            let mut text = Vec::new();
            match &from {
                Some(path) => {
                    text = std::fs::read(path)
                        .with_context(|| format!("{} can't be read", path.display()))?;
                }
                None => {
                    std::io::stdin().read_to_end(&mut text)?;
                }
            }
            let text = String::from_utf8(text).context("the text is not in UTF-8")?;
            // Without the model it is found by its words, and by its meaning
            // after the next `axil files sync`.
            let embedder = match has_document_model() {
                true => Some(document_embedder()?),
                false => None,
            };
            to_value(library.finish_job(&id, &text, !unsure, embedder.as_deref())?)?
        }
        Some(JobsCommand::Skip { ids }) => {
            json!({ "skipped": ids.len(), "waiting": library.skip_jobs(&ids)? })
        }
    };
    out.print(&answer);
    Ok(())
}
