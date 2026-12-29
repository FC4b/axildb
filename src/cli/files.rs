//! `axil files`: what the documents of a person say.

use std::fmt::Write;
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use axildb::files::{self, Calculation, Content, Document, Limits, Place};
use clap::Subcommand;

use crate::Output;

#[derive(Subcommand)]
pub(crate) enum FilesCommand {
    /// Add folders or files to ask questions about, and read them.
    ///
    /// They are kept beside the memory, in a database of their own. A folder
    /// stays added: `axil files sync` finds what is new in it. Everything can
    /// be found by its words as soon as it is read, and by its meaning once it
    /// is embedded, which takes longer. If that is stopped, `axil files sync`
    /// goes on with it.
    #[cfg(all(feature = "fts", feature = "vector"))]
    Add {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Read only, and embed later with `axil files sync`.
        #[arg(long)]
        words_only: bool,
    },
    /// Read what is new or changed in the folders and files that were added,
    /// and forget what is gone.
    #[cfg(all(feature = "fts", feature = "vector"))]
    Sync {
        /// Read only, and embed later.
        #[arg(long)]
        words_only: bool,
    },
    /// Find what the documents say about a question.
    ///
    /// Each hit names its source: the file with its page, slide, sheet and
    /// rows, or lines.
    #[cfg(all(feature = "fts", feature = "vector"))]
    Search {
        question: String,
        /// The most hits.
        #[arg(long, visible_alias = "top-k", default_value_t = 5)]
        limit: usize,
        /// Only in files with this in their path.
        #[arg(long)]
        file: Option<String>,
        /// Stop before the hits have more tokens than this, counted as four
        /// bytes each. The first hit is always given.
        #[arg(long)]
        max_tokens: Option<usize>,
        /// Look for the words only, without the model.
        #[arg(long)]
        words_only: bool,
    },
    /// List the documents, with what couldn't be read of them.
    #[cfg(all(feature = "fts", feature = "vector"))]
    List,
    /// Show what was added, and how much of it can be found.
    #[cfg(all(feature = "fts", feature = "vector"))]
    Status,
    /// Forget a folder or file that was added. The file itself stays.
    #[cfg(all(feature = "fts", feature = "vector"))]
    Remove { path: PathBuf },
    /// Calculate with the rows of a table: a sheet, a CSV file, or a table in a
    /// Word file, a web page or a slide.
    ///
    /// Say first only which file, to see what tables and columns it has. Then
    /// say what to calculate, and from which rows:
    ///
    ///   axil files table sales.xlsx
    ///   axil files table sales.xlsx --sum Units --by City --where "Date = 2025"
    ///
    /// The result names the rows it comes from. With conditions alone, those
    /// rows are shown.
    Table {
        /// Files, or a part of the path of documents that were added: `2025`
        /// is all tables with that in their path, taken together.
        #[arg(required = true)]
        files: Vec<String>,
        /// Only the sheet of this name, or `table 2` or `slide 5`.
        #[arg(long)]
        sheet: Option<String>,
        /// The row with the names of the columns, if the wrong one is taken.
        #[arg(long)]
        header: Option<u32>,
        /// Take an empty cell of this column as the one above it, where a name
        /// is only in the first of the rows it is for. Merged cells are known.
        #[arg(long, value_name = "COLUMN")]
        fill: Vec<String>,
        /// Only rows for which this holds: `City = Lyon`, `Unit price >= 12.5`,
        /// `Date = 2025-03`, `Name contains ltd`. All of several must hold.
        #[arg(long = "where", value_name = "CONDITION")]
        filter: Vec<String>,
        /// Add up a column.
        #[arg(long, value_name = "COLUMN")]
        sum: Vec<String>,
        #[arg(long, value_name = "COLUMN", visible_alias = "avg")]
        average: Vec<String>,
        /// The smallest number, or the first date.
        #[arg(long, value_name = "COLUMN")]
        min: Vec<String>,
        /// The largest number, or the last date.
        #[arg(long, value_name = "COLUMN")]
        max: Vec<String>,
        /// A result for each value of a column, the largest first, or for each
        /// month or year of a date: `Date:month`.
        #[arg(long, value_name = "COLUMN")]
        by: Vec<String>,
        /// The most results or rows.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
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
        /// The passages it is cut into, as they are found, in place of its
        /// content.
        #[arg(long, conflicts_with = "text")]
        passages: bool,
    },
}

/// Run `command` on the documents of the memory at `memory`.
pub(crate) fn run(
    command: FilesCommand,
    memory: impl Fn() -> Result<PathBuf>,
    out: &Output,
) -> Result<()> {
    match command {
        #[cfg(all(feature = "fts", feature = "vector"))]
        FilesCommand::Add { paths, words_only } => {
            let library = library::of(memory()?);
            library.add(&paths)?;
            library::sync(&library, words_only, out)
        }
        #[cfg(all(feature = "fts", feature = "vector"))]
        FilesCommand::Sync { words_only } => {
            library::sync(&library::existing(memory()?)?, words_only, out)
        }
        #[cfg(all(feature = "fts", feature = "vector"))]
        FilesCommand::Search {
            question,
            limit,
            file,
            max_tokens,
            words_only,
        } => {
            let question = files::Question {
                text: &question,
                limit,
                file: file.as_deref(),
                bytes: max_tokens.map(|tokens| tokens.saturating_mul(4)),
            };
            library::search(&library::existing(memory()?)?, &question, words_only, out)
        }
        #[cfg(all(feature = "fts", feature = "vector"))]
        FilesCommand::List => {
            let list = library::existing(memory()?)?.list()?;
            let list = list.iter().map(serde_json::to_value);
            out.print_array(&list.collect::<Result<Vec<_>, _>>()?);
            Ok(())
        }
        #[cfg(all(feature = "fts", feature = "vector"))]
        FilesCommand::Status => library::status(&library::existing(memory()?)?, out),
        #[cfg(all(feature = "fts", feature = "vector"))]
        FilesCommand::Remove { path } => {
            let forgotten = library::existing(memory()?)?.remove(&path)?;
            out.print(&serde_json::json!({ "forgotten": forgotten }));
            Ok(())
        }
        FilesCommand::Table {
            files,
            sheet,
            header,
            fill,
            filter,
            sum,
            average,
            min,
            max,
            by,
            limit,
        } => {
            let files = tables_named(&files, memory)?;
            let what = Calculation {
                sheet,
                header,
                fill,
                filter,
                sum,
                average,
                min,
                max,
                by,
                limit,
            };
            match what.is_empty() {
                true => {
                    let tables = files::describe(&files, &what)?.into_iter();
                    let tables = tables.map(serde_json::to_value);
                    out.print_array(&tables.collect::<Result<Vec<_>, _>>()?);
                }
                false => out.print(&serde_json::to_value(files::calculate(&files, &what)?)?),
            }
            Ok(())
        }
        FilesCommand::Read {
            file,
            text,
            passages,
        } => {
            let document = files::read(&file, &Limits::default())
                .map_err(|e| anyhow!("{} can't be read: {e}", file.display()))?;
            if text {
                for warning in &document.warnings {
                    out.status(&format!("warning: {warning}"));
                }
                outln!("{}", as_text(&document));
            } else if passages {
                out.print(&serde_json::to_value(document.passages())?);
            } else {
                out.print(&serde_json::to_value(&document)?);
            }
            Ok(())
        }
    }
}

/// The files with these names: those that are there, or else the documents
/// with the name in their path.
fn tables_named(names: &[String], memory: impl Fn() -> Result<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    // One file can have several names, and is counted once.
    let mut seen = std::collections::HashSet::new();
    let mut is_new = |path: &PathBuf| {
        let own = std::fs::canonicalize(path);
        seen.insert(own.unwrap_or_else(|_| path.clone()))
    };
    for name in names {
        let path = PathBuf::from(name);
        if path.is_file() {
            found.extend(is_new(&path).then_some(path));
            continue;
        }
        #[cfg(all(feature = "fts", feature = "vector"))]
        let added = match library::of(memory()?) {
            library if library.exists() => library.files_with(name)?,
            _ => Vec::new(),
        };
        #[cfg(not(all(feature = "fts", feature = "vector")))]
        let added = {
            let _ = &memory;
            Vec::<PathBuf>::new()
        };
        if added.is_empty() {
            return Err(anyhow!(
                "there is no file \"{name}\", and no document with that in its path was added"
            ));
        }
        found.extend(added.into_iter().filter(&mut is_new));
    }
    Ok(found)
}

#[cfg(all(feature = "fts", feature = "vector"))]
pub(crate) use library::{existing as library_of, NAMED};

/// The commands on the documents that were added.
#[cfg(all(feature = "fts", feature = "vector"))]
mod library {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use anyhow::{bail, Result};
    use axildb::bundle::{document_embedder, document_library, has_document_model};
    use axildb::files::{Library, Progress, Question};
    use serde_json::json;

    use crate::{cli_io, Output, OutputFormat};

    /// The most files that are named in a report. An agent reads all of it, and
    /// a folder of scans has a warning for each.
    pub(crate) const NAMED: usize = 20;

    /// How often a run that nobody watches says how far it is.
    const SAY: Duration = Duration::from_secs(30);

    pub(super) fn of(memory: PathBuf) -> Library {
        document_library(&memory)
    }

    pub(crate) fn existing(memory: PathBuf) -> Result<Library> {
        let library = of(memory);
        if !library.exists() {
            bail!("no documents yet: `axil files add <folder>` reads those in a folder");
        }
        Ok(library)
    }

    pub(super) fn sync(library: &Library, words_only: bool, out: &Output) -> Result<()> {
        let mut show = Show::new(out);
        let report = library.sync(&mut |progress| show.show(progress))?;
        show.clear();
        let mut summary = json!({
            "added": report.added.len(),
            "changed": report.changed.len(),
            "moved": report.moved.len(),
            "copies": report.copies.len(),
            "gone": report.gone.len(),
            "unchanged": report.unchanged,
            "passages": report.passages,
        });
        if !words_only && cfg!(feature = "embed") {
            // The model isn't loaded, nor downloaded, for nothing.
            let waits = library
                .list()?
                .iter()
                .any(|doc| doc.embedded < doc.passages);
            let mut embedded = 0;
            if waits {
                let embedder = document_embedder()?;
                embedded = library.embed(&*embedder, &mut |progress| show.show(progress))?;
                show.clear();
            }
            summary["embedded"] = json!(embedded);
        }
        for (name, list) in [("failed", &report.failed), ("warnings", &report.warnings)] {
            if !list.is_empty() {
                summary[name] = json!(list[..list.len().min(NAMED)]);
            }
            if list.len() > NAMED {
                summary[format!("more_{name}")] = json!(list.len() - NAMED);
                out.status(&format!("all {name} are in `axil files list`"));
            }
        }
        if !report.other_kinds.is_empty() {
            summary["other_kinds"] = json!(report.other_kinds);
        }
        let jobs = library.jobs(None)?.waiting;
        if jobs > 0 {
            summary["jobs"] = json!(jobs);
            out.status(&format!(
                "{jobs} pages have pictures Axil can't read, and the AI you work with can: \
                 `axil jobs`"
            ));
        }
        out.print(&summary);
        Ok(())
    }

    pub(super) fn search(
        library: &Library,
        question: &Question,
        words_only: bool,
        out: &Output,
    ) -> Result<()> {
        let embedder = match words_only || !has_document_model() {
            true => None,
            false => Some(document_embedder()?),
        };
        if embedder.is_none() && !words_only {
            out.status("the model for documents is not installed, so this looks for words only");
        }
        let answers = library.search(question, embedder.as_deref())?;
        if answers.not_embedded > 0 {
            out.status(&format!(
                "{} passages can't be found by their meaning yet: run `axil files sync`",
                answers.not_embedded
            ));
        }
        match out.format {
            OutputFormat::Table => {
                for hit in &answers.hits {
                    outln!("{:.3}  {}", hit.score, hit.source);
                    if let Some(quote) = &hit.quote {
                        outln!("       {quote}");
                    }
                }
            }
            _ => out.print(&serde_json::to_value(&answers)?),
        }
        Ok(())
    }

    pub(super) fn status(library: &Library, out: &Output) -> Result<()> {
        let list = library.list()?;
        let sum = |count: fn(&axildb::files::Entry) -> usize| list.iter().map(count).sum::<usize>();
        out.print(&json!({
            "database": library.path(),
            "sources": library.sources()?,
            "documents": list.len(),
            "not_read": sum(|doc| doc.error.is_some() as usize),
            "read_in_part": sum(|doc| !doc.warnings.is_empty() as usize),
            "passages": sum(|doc| doc.passages),
            "embedded": sum(|doc| doc.embedded),
            "jobs": library.jobs(None)?.waiting,
        }));
        Ok(())
    }

    /// Shows how far a run is: a bar for someone who watches, a line now and
    /// then for a log.
    struct Show<'a> {
        out: &'a Output,
        bar: Option<indicatif::ProgressBar>,
        said: Instant,
    }

    impl<'a> Show<'a> {
        fn new(out: &'a Output) -> Self {
            Self {
                out,
                bar: None,
                said: Instant::now(),
            }
        }

        fn show(&mut self, progress: Progress) {
            let (done, of, what) = match progress {
                Progress::Reading { done, of, path } => {
                    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                    (done, of, format!("files read, {name}"))
                }
                Progress::Embedding { done, of } => (done, of, "passages embedded".into()),
            };
            if self.out.quiet {
                return;
            }
            if !cli_io::stderr_is_terminal() {
                if self.said.elapsed() >= SAY {
                    self.said = Instant::now();
                    self.out.status(&format!("{done} of {of} {what}"));
                }
                return;
            }
            let bar = self.bar.get_or_insert_with(|| {
                let bar = indicatif::ProgressBar::new(0);
                let style = "  {bar:30.cyan/blue} {pos}/{len} {msg}  ({eta} left)";
                if let Ok(style) = indicatif::ProgressStyle::with_template(style) {
                    bar.set_style(style.progress_chars("=> "));
                }
                bar
            });
            bar.set_length(of as u64);
            bar.set_position(done as u64);
            bar.set_message(what);
        }

        fn clear(&mut self) {
            if let Some(bar) = self.bar.take() {
                bar.finish_and_clear();
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_with_two_names_is_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sales.csv");
        std::fs::write(&file, "City,Units\nKiel,3\n").unwrap();
        let other = dir.path().join(".").join("sales.csv");
        let names = [&file, &other, &file].map(|path| path.display().to_string());
        let memory = || Ok(dir.path().join("memory.axil"));
        assert_eq!(tables_named(&names, memory).unwrap(), [file]);
    }
}
