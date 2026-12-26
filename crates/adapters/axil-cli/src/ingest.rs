//! `axil ingest <dir>`: the text files of a folder as records of a table, kept
//! in step with the folder on every later run.
//!
//! The records themselves say what is stored: each carries the path and the
//! content hash of its file, and its place among the file's chunks. The state
//! file beside the database only saves reading a file again to hash it, so
//! losing it, sharing it between databases or ingesting into another table
//! can neither skip a file that isn't stored nor store one twice.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{json, Map, Value};

use axil_core::{Axil, RecordId};

use crate::Output;

/// `source` of the records this command writes.
const SOURCE: &str = "ingest";

/// How many file names a report lists before it only counts.
const LISTED: usize = 20;

/// Kinds of documents people expect an ingest to read and it can't: the
/// report counts them, so a folder of PDFs doesn't look empty.
const UNREAD_KINDS: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "xls", "xlsx", "xlsm", "ods", "csv", "tsv", "ppt", "pptx",
    "odp", "html", "htm", "epub",
];

/// What to ingest, and how.
pub(crate) struct Options<'a> {
    /// The folder, canonicalized.
    pub root: &'a Path,
    pub recursive: bool,
    /// Lower-case extensions without the dot.
    pub exts: &'a HashSet<String>,
    /// Path parts that leave a file out.
    pub exclude: &'a [String],
    pub table: &'a str,
    pub chunk_bytes: usize,
    pub state_path: &'a Path,
    /// Store every file again, also an unchanged one.
    pub force: bool,
    /// Remove the records of files that are gone from the folder.
    pub prune: bool,
}

/// The files of a folder, by what an ingest does with them.
#[derive(Default)]
pub(crate) struct Candidates {
    /// Files to ingest, with their sizes, in path order.
    pub files: Vec<(PathBuf, u64)>,
    /// Documents of a kind it can't read, counted by extension.
    pub unread: BTreeMap<String, usize>,
    /// Whether the folder holds any file at all.
    pub any_file: bool,
}

/// Collect what lies under the folder. The dry run (`--stats`) and the real
/// one see the same set.
pub(crate) fn collect(options: &Options) -> Candidates {
    let is_excluded = |path: &Path| {
        let s = path.to_string_lossy();
        options.exclude.iter().any(|p| s.contains(p))
    };
    let mut found = Candidates::default();
    let walker = walkdir::WalkDir::new(options.root)
        .max_depth(if options.recursive { 32 } else { 1 })
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| !is_excluded(e.path()));
    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        found.any_file = true;
        let path = entry.into_path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if options.exts.contains(&ext) {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            found.files.push((path, size));
        } else if UNREAD_KINDS.contains(&ext.as_str()) {
            *found.unread.entry(ext).or_default() += 1;
        }
    }
    found
}

/// One stored chunk of a file.
struct Stored {
    id: RecordId,
    index: u64,
    count: u64,
    hash: String,
    /// Which of several copies recall shows, the greatest: one that isn't
    /// superseded, then the newest. Ids don't tell: two of the same
    /// millisecond are in random order.
    rank: (bool, i64, usize),
}

/// The chunks a table holds, by the path of their file.
pub(crate) struct Index {
    files: HashMap<String, Vec<Stored>>,
}

impl Index {
    /// Read what `table` holds from earlier ingests.
    pub(crate) fn load(db: &Axil, table: &str) -> Result<Self> {
        let mut files: HashMap<String, Vec<Stored>> = HashMap::new();
        for (position, record) in db.list(table)?.into_iter().enumerate() {
            let text = |key: &str| record.data.get(key).and_then(Value::as_str);
            let number = |key: &str| record.data.get(key).and_then(Value::as_u64);
            if text("source") != Some(SOURCE) {
                continue;
            }
            let Some(path) = text("abs_path") else {
                continue;
            };
            files.entry(path.to_string()).or_default().push(Stored {
                index: number("chunk_idx").unwrap_or(0),
                count: number("chunk_count").unwrap_or(0),
                hash: text("file_hash").unwrap_or_default().to_string(),
                rank: (
                    !axil_core::is_superseded_record(&record),
                    record.created_at.timestamp_micros(),
                    position,
                ),
                id: record.id,
            });
        }
        Ok(Self { files })
    }

    /// Whether the content with this hash is stored whole for `path`, and
    /// then the ids that are not part of it: a second copy, or the chunks of
    /// an earlier version. Of several copies the one that recall shows is
    /// kept: storing it marked the older ones as superseded.
    fn spare(&self, path: &str, hash: &str) -> Option<Vec<RecordId>> {
        let stored = self.files.get(path)?;
        // By chunk count, as `--chunk-bytes` may have changed in between.
        let mut sets: BTreeMap<u64, HashMap<u64, &Stored>> = BTreeMap::new();
        for chunk in stored.iter().filter(|c| c.hash == hash) {
            let slot = sets
                .entry(chunk.count)
                .or_default()
                .entry(chunk.index)
                .or_insert(chunk);
            if chunk.rank > slot.rank {
                *slot = chunk;
            }
        }
        let kept: Vec<&RecordId> = sets
            .iter()
            .filter(|(count, set)| **count > 0 && (0..**count).all(|i| set.contains_key(&i)))
            .max_by_key(|(_, set)| set.values().map(|c| c.rank).max())
            .map(|(_, set)| set.values().map(|c| &c.id).collect())?;
        Some(
            stored
                .iter()
                .filter(|c| !kept.contains(&&c.id))
                .map(|c| c.id.clone())
                .collect(),
        )
    }

    /// Drop `ids` from what is known of `path`.
    fn forget(&mut self, path: &str, ids: &[RecordId]) {
        if let Some(stored) = self.files.get_mut(path) {
            stored.retain(|c| !ids.contains(&c.id));
            if stored.is_empty() {
                self.files.remove(path);
            }
        }
    }

    /// Files under `root` that are stored but no longer exist under that
    /// name. A file whose state can't be told, such as one on a share that
    /// doesn't answer, counts as there; so does one this run's `--ext` or
    /// `--exclude` leaves out.
    fn gone(&self, root: &Path) -> Vec<String> {
        let mut gone: Vec<String> = self
            .files
            .keys()
            .filter(|p| {
                let path = Path::new(p);
                match path.canonicalize() {
                    // Where names ignore case, a file renamed from `Note.md`
                    // to `note.md` is still found by its old name.
                    Ok(real) => {
                        real != path
                            && real.starts_with(root)
                            && real.to_string_lossy().to_lowercase() == p.to_lowercase()
                    }
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound && path.starts_with(root),
                }
            })
            .cloned()
            .collect();
        gone.sort();
        gone
    }

    /// Whether any chunk of `path` is stored.
    pub(crate) fn has(&self, path: &Path) -> bool {
        self.files.contains_key(&path.display().to_string())
    }
}

/// Seconds since the epoch and size, to tell that a file wasn't touched.
fn stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let secs = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((secs.as_secs(), meta.len()))
}

/// The hash the state file remembers for a file with this stamp.
fn remembered(state: &Map<String, Value>, key: &str, stamp: Option<(u64, u64)>) -> Option<String> {
    let entry = state.get(key)?;
    let (secs, size) = stamp?;
    // The size too: an edit within the second of the last run keeps the time.
    let same = entry.get("mtime").and_then(Value::as_u64) == Some(secs)
        && entry.get("size").and_then(Value::as_u64) == Some(size);
    let hash = entry.get("hash").and_then(Value::as_str)?;
    same.then(|| hash.to_string())
}

/// The state file. One that is missing or damaged only costs time.
pub(crate) fn read_state(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn delete_all(db: &Axil, ids: &[RecordId]) -> usize {
    ids.iter()
        .filter(|id| db.delete(id).unwrap_or(false))
        .count()
}

/// What storing one file came to.
enum Outcome {
    Stored(Vec<Stored>),
    /// The first error, and how many chunks had it.
    Failed(String, usize),
}

/// Store the chunks of one file, all of them or none.
fn store_file(db: &Axil, options: &Options, path: &Path, chunks: &[String], hash: &str) -> Outcome {
    let rel = path.strip_prefix(options.root).unwrap_or(path);
    let mut stored: Vec<Stored> = Vec::with_capacity(chunks.len());
    // Ids of chunks whose insert failed but may still be persisted.
    let mut failed: Vec<RecordId> = Vec::new();
    let mut first_error: Option<String> = None;
    let now = chrono::Utc::now();
    for (index, chunk) in chunks.iter().enumerate() {
        let record = axil_core::Record::new(
            options.table,
            json!({
                "path": rel.display().to_string(),
                "abs_path": path.display().to_string(),
                "chunk_idx": index,
                "chunk_count": chunks.len(),
                "content": chunk,
                "file_hash": hash,
                "source": SOURCE,
            }),
        );
        // `insert` persists the record before its index hooks run, so an Err
        // can leave a half-indexed copy behind under an id the error doesn't
        // carry. Fixing the id up front lets the retry delete that copy
        // instead of stacking a second one beside it, and lets a final
        // failure hand the id to the rollback below.
        let id = record.id.clone();
        // One retry: a passing problem (e.g. fetching the embedding model)
        // shouldn't fail a whole file.
        let inserted = db.insert_preserving(record.clone()).or_else(|first| {
            let _ = db.delete(&id);
            db.insert_preserving(record).map_err(|_| first)
        });
        match inserted {
            Ok(record) => stored.push(Stored {
                id: record.id,
                index: index as u64,
                count: chunks.len() as u64,
                hash: hash.to_string(),
                rank: (true, now.timestamp_micros(), index),
            }),
            Err(e) => {
                failed.push(id);
                first_error.get_or_insert_with(|| format!("chunk {index}: {e}"));
            }
        }
    }
    match first_error {
        None => Outcome::Stored(stored),
        Some(error) => {
            // An incomplete file would answer from the part that got in.
            let count = failed.len();
            failed.extend(stored.into_iter().map(|c| c.id));
            delete_all(db, &failed);
            show_again(db, options.table, &failed);
            Outcome::Failed(error, count)
        }
    }
}

/// Undo what records that were taken back did to others: each insert hides
/// the older records that look nearly the same, such as the earlier version
/// of the same chunk.
fn show_again(db: &Axil, table: &str, taken_back: &[RecordId]) {
    let taken_back: HashSet<String> = taken_back.iter().map(|id| id.to_string()).collect();
    for record in db.list(table).unwrap_or_default() {
        let hidden_by = record.data.get("_superseded_by").and_then(Value::as_str);
        if !hidden_by.is_some_and(|id| taken_back.contains(id)) {
            continue;
        }
        let mut data = record.data;
        if let Some(fields) = data.as_object_mut() {
            fields.remove("_superseded");
            fields.remove("_superseded_by");
        }
        // The record is written before the index hooks run, and it is they
        // that fail here.
        let _ = db.update(&record.id, data);
    }
}

/// Bring `options.table` in step with the folder, and report what changed.
///
/// `index` is what the table holds; it is kept up to date, so a watch loop
/// loads it once.
pub(crate) fn run_pass(
    db: &Axil,
    options: &Options,
    candidates: &Candidates,
    index: &mut Index,
    out: &Output,
) -> Result<Value> {
    let mut state = read_state(options.state_path);
    let total = candidates.files.len();
    let started = std::time::Instant::now();
    let (mut ingested, mut skipped, mut failed) = (0usize, 0usize, 0usize);
    let (mut chunks_written, mut spare_removed) = (0usize, 0usize);
    let mut unreadable: Vec<String> = Vec::new();

    for (n, (path, _)) in candidates.files.iter().enumerate() {
        let key = path.display().to_string();
        let rel = path.strip_prefix(options.root).unwrap_or(path);
        let now = stamp(path);

        let mut content: Option<String> = None;
        let hash = match remembered(&state, &key, now) {
            Some(hash) => hash,
            None => {
                let text = match std::fs::read_to_string(path) {
                    Ok(text) => text,
                    Err(_) => {
                        skipped += 1;
                        unreadable.push(rel.display().to_string());
                        continue;
                    }
                };
                // The indexer's hash, so one function catches changes everywhere.
                let hash = axil_indexer::indexer::hash_content(&text);
                content = Some(text);
                hash
            }
        };

        if !options.force {
            if let Some(spare) = index.spare(&key, &hash) {
                spare_removed += delete_all(db, &spare);
                index.forget(&key, &spare);
                let ids = index.files.get(&key).map(|s| ids_in_order(s));
                state.insert(key, state_entry(&hash, now, &ids.unwrap_or_default()));
                skipped += 1;
                if (n + 1) % 50 == 0 {
                    out.status(&format!(
                        "[ingest] {}/{total} scanned ({skipped} skipped)",
                        n + 1
                    ));
                }
                continue;
            }
        }

        // The state file knew the hash, but the table doesn't hold the file.
        let content = match content.map_or_else(|| std::fs::read_to_string(path), Ok) {
            Ok(text) => text,
            Err(_) => {
                skipped += 1;
                unreadable.push(rel.display().to_string());
                continue;
            }
        };
        let hash = axil_indexer::indexer::hash_content(&content);

        // The new chunks replace every earlier one of this path. Those go
        // last: until the new ones are all stored, the file answers with its
        // old text, and what an interruption leaves is sorted out by the next
        // run.
        let prior: Vec<RecordId> = index
            .files
            .get(&key)
            .map(|s| s.iter().map(|c| c.id.clone()).collect())
            .unwrap_or_default();
        let chunks = match content.trim() {
            "" => Vec::new(),
            _ => chunk_text(&content, options.chunk_bytes),
        };
        let stored = match store_file(db, options, path, &chunks, &hash) {
            Outcome::Stored(stored) => stored,
            Outcome::Failed(error, count) => {
                failed += 1;
                state.remove(&key);
                out.status(&format!(
                    "[ingest] {} FAILED ({count}/{} chunks): {error} — will retry on the next run",
                    rel.display(),
                    chunks.len(),
                ));
                continue;
            }
        };
        let replaced = delete_all(db, &prior);
        index.forget(&key, &prior);
        if stored.is_empty() {
            state.remove(&key);
            skipped += 1;
            continue;
        }
        chunks_written += stored.len();
        state.insert(key.clone(), state_entry(&hash, now, &ids_in_order(&stored)));
        index.files.insert(key, stored);
        ingested += 1;
        if replaced > 0 {
            out.status(&format!(
                "[ingest] {} replaced {replaced} earlier chunk(s)",
                rel.display()
            ));
        }
        // Checkpoint every 20 files so a crash loses little work.
        if ingested % 20 == 0 {
            let _ = std::fs::write(options.state_path, serde_json::to_string(&state)?);
        }
        if (n + 1) % 10 == 0 || n + 1 == total {
            let rate = (n + 1) as f64 / started.elapsed().as_secs_f64().max(0.001);
            out.status(&format!(
                "[ingest] {}/{total} files | {chunks_written} chunks | {rate:.1} files/s",
                n + 1
            ));
        }
    }

    let gone = index.gone(options.root);
    let gone_records: usize = gone.iter().map(|p| index.files[p].len()).sum();
    let mut pruned = 0usize;
    if options.prune && !gone.is_empty() {
        if candidates.any_file {
            for path in &gone {
                let ids: Vec<RecordId> = index.files[path].iter().map(|c| c.id.clone()).collect();
                pruned += delete_all(db, &ids);
                index.forget(path, &ids);
                state.remove(path);
            }
        } else {
            // What an unplugged drive or an unmounted share looks like.
            out.status(
                "[ingest] the folder has no files at all, so --prune removed nothing: \
                 is the drive connected?",
            );
        }
    }

    std::fs::write(options.state_path, serde_json::to_string_pretty(&state)?)?;

    Ok(json!({
        "root": options.root.display().to_string(),
        "files_total": total,
        "files_ingested": ingested,
        "files_skipped": skipped,
        "files_failed": failed,
        "files_unreadable": unreadable.len(),
        "unreadable": unreadable.iter().take(LISTED).collect::<Vec<_>>(),
        "files_other_kinds": candidates.unread,
        "files_gone": gone.len(),
        "gone": relative(&gone, options.root),
        "gone_records": gone_records,
        "records_pruned": pruned,
        "duplicates_removed": spare_removed,
        "chunks_written": chunks_written,
        "elapsed_sec": started.elapsed().as_secs_f64(),
        "state_file": options.state_path.display().to_string(),
        "table": options.table,
    }))
}

/// Say what the report holds that the user should act on.
pub(crate) fn print_notes(report: &Value, out: &Output) {
    let count = |key: &str| report[key].as_u64().unwrap_or(0);
    if let Some(kinds) = report["files_other_kinds"]
        .as_object()
        .filter(|k| !k.is_empty())
    {
        let list: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
        out.status(&format!(
            "[ingest] not read: {}. It reads text; convert the others to text or Markdown \
             first, or name a text format with --ext",
            list.join(", ")
        ));
    }
    if count("files_unreadable") > 0 {
        out.status(&format!(
            "[ingest] {} file(s) are not UTF-8 text and were left out, see `unreadable`",
            count("files_unreadable")
        ));
    }
    if count("duplicates_removed") > 0 {
        out.status(&format!(
            "[ingest] removed {} doubled or outdated chunk(s) of unchanged files",
            count("duplicates_removed")
        ));
    }
    if count("files_gone") > 0 && count("records_pruned") == 0 {
        out.status(&format!(
            "[ingest] {} file(s) are gone from the folder; their {} chunk(s) stay in `{}` and \
             still answer. Remove them with --prune",
            count("files_gone"),
            count("gone_records"),
            report["table"].as_str().unwrap_or_default(),
        ));
    }
}

fn relative(paths: &[String], root: &Path) -> Vec<String> {
    paths
        .iter()
        .take(LISTED)
        .map(|p| {
            let path = Path::new(p);
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .collect()
}

fn ids_in_order(stored: &[Stored]) -> Vec<String> {
    let mut chunks: Vec<&Stored> = stored.iter().collect();
    chunks.sort_by_key(|c| c.index);
    chunks.iter().map(|c| c.id.to_string()).collect()
}

fn state_entry(hash: &str, stamp: Option<(u64, u64)>, ids: &[String]) -> Value {
    json!({
        "hash": hash,
        "mtime": stamp.map(|(secs, _)| secs),
        "size": stamp.map(|(_, size)| size),
        "chunks": ids.len(),
        "record_ids": ids,
        "ingested_at": chrono::Utc::now().to_rfc3339(),
    })
}

/// Split text into chunks of at most `max_bytes`, splitting on paragraph boundaries.
/// Falls back to hard-wrap when a single paragraph exceeds the cap.
fn chunk_text(text: &str, max_bytes: usize) -> Vec<String> {
    // Guard against `max_bytes == 0` which would make the hard-wrap loop
    // never advance, and clamp tiny values so a single codepoint longer
    // than `max_bytes` can still emit. `min_chunk_bytes = 4` is enough
    // for the widest valid UTF-8 codepoint.
    let max_bytes = max_bytes.max(4);
    if text.len() <= max_bytes {
        return vec![text.trim().to_string()];
    }
    let paragraphs: Vec<&str> = text
        .split("\n\n")
        .filter(|p| !p.trim().is_empty())
        .collect();
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for para in paragraphs {
        if para.len() > max_bytes {
            // Flush current, then hard-wrap this long paragraph.
            if !current.is_empty() {
                chunks.push(current.trim().to_string());
                current = String::new();
            }
            let bytes = para.as_bytes();
            let mut start = 0;
            while start < bytes.len() {
                let mut end = (start + max_bytes).min(bytes.len());
                // Back off to a UTF-8 boundary so we don't slice mid-codepoint.
                while end > start && !para.is_char_boundary(end) {
                    end -= 1;
                }
                // If backing off collapsed the window to zero (first
                // codepoint at `start` is longer than `max_bytes`), walk
                // forward past that codepoint so the loop always makes
                // progress.
                if end == start {
                    end = (start + 1).min(bytes.len());
                    while end < bytes.len() && !para.is_char_boundary(end) {
                        end += 1;
                    }
                }
                chunks.push(para[start..end].trim().to_string());
                start = end;
            }
            continue;
        }
        if current.len() + para.len() + 2 > max_bytes && !current.is_empty() {
            chunks.push(current.trim().to_string());
            current = String::new();
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(para);
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim().to_string());
    }
    chunks.into_iter().filter(|c| !c.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axil_core::plugin::{Capability, Engine, VectorIndex};
    use axil_core::Record;

    use crate::OutputFormat;

    /// A vector index whose insert hook fails its first `failures` calls: the
    /// shape of a passing auto-embed error, which `Axil::insert` reports only
    /// after the record is already persisted.
    struct FlakyIndex {
        failures: std::sync::Arc<AtomicUsize>,
    }

    impl Engine for FlakyIndex {
        fn name(&self) -> &str {
            "flaky"
        }

        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::VectorSearch]
        }

        fn on_record_insert(&self, _record: &Record) -> axil_core::Result<()> {
            let left = self.failures.load(Ordering::SeqCst);
            if left > 0 {
                self.failures.store(left - 1, Ordering::SeqCst);
                return Err(axil_core::AxilError::plugin("injected index failure"));
            }
            Ok(())
        }

        fn on_record_delete(&self, _id: &RecordId) -> axil_core::Result<()> {
            Ok(())
        }
    }

    impl VectorIndex for FlakyIndex {
        fn add(&self, _id: RecordId, _vector: &[f32]) -> axil_core::Result<()> {
            Ok(())
        }

        fn search(&self, _query: &[f32], _top_k: usize) -> axil_core::Result<Vec<(RecordId, f32)>> {
            Ok(Vec::new())
        }

        fn count(&self) -> usize {
            0
        }

        fn dimensions(&self) -> usize {
            3
        }
    }

    /// A folder, a state file outside it, and a database.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        state: PathBuf,
        failures: std::sync::Arc<AtomicUsize>,
        db: Axil,
    }

    impl Fixture {
        fn new(failures: usize) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let root = base.join("docs");
            std::fs::create_dir(&root).unwrap();
            let failures = std::sync::Arc::new(AtomicUsize::new(failures));
            let db = Axil::open(base.join("memory.axil"))
                .with_vector_index(Box::new(FlakyIndex {
                    failures: failures.clone(),
                }))
                .build()
                .unwrap();
            Self {
                root,
                state: base.join("ingest.state.json"),
                failures,
                db,
                _dir: dir,
            }
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.root.join(name), text).unwrap();
        }

        /// One run in a process of its own: the index is read afresh.
        fn run(&self, table: &str, change: impl Fn(&mut Options)) -> Value {
            let exts: HashSet<String> = ["md", "txt"].map(String::from).into();
            let mut options = Options {
                root: &self.root,
                recursive: true,
                exts: &exts,
                exclude: &[],
                table,
                chunk_bytes: 40,
                state_path: &self.state,
                force: false,
                prune: false,
            };
            change(&mut options);
            let out = Output {
                format: OutputFormat::Json,
                quiet: true,
                jsonl: false,
            };
            let mut index = Index::load(&self.db, table).unwrap();
            run_pass(&self.db, &options, &collect(&options), &mut index, &out).unwrap()
        }

        fn ids(&self, table: &str) -> Vec<String> {
            let mut ids: Vec<String> = self
                .db
                .list(table)
                .unwrap()
                .iter()
                .map(|r| r.id.to_string())
                .collect();
            ids.sort();
            ids
        }

        fn state(&self) -> Map<String, Value> {
            read_state(&self.state)
        }
    }

    const TWO_CHUNKS: &str =
        "The first paragraph of the note.\n\nThe second paragraph of the note.\n";

    #[test]
    fn retried_chunk_insert_leaves_no_duplicate() {
        let f = Fixture::new(1);
        f.write("note.md", "One short paragraph.\n");
        let report = f.run("notes", |_| ());
        assert_eq!(report["files_ingested"], 1, "report: {report}");
        let ids = f.ids("notes");
        assert_eq!(
            ids.len(),
            1,
            "the failed first attempt must not leave a copy"
        );
        let entry = f.state().into_iter().next().unwrap().1;
        assert_eq!(entry["record_ids"], json!(ids));
    }

    #[test]
    fn failed_chunk_insert_rolls_back_every_persisted_copy() {
        let f = Fixture::new(2);
        f.write("note.md", "One short paragraph.\n");
        let report = f.run("notes", |_| ());
        assert_eq!(report["files_failed"], 1, "report: {report}");
        assert!(f.ids("notes").is_empty());
        // The next run stores it.
        assert_eq!(f.run("notes", |_| ())["files_ingested"], 1);
        assert_eq!(f.ids("notes").len(), 1);
    }

    #[test]
    fn a_file_that_fails_to_store_keeps_its_old_text() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        let before = f.ids("notes");
        // What an insert does to the record it looks like, and then the
        // insert's own chunk is taken back.
        let hidden = f.db.list("notes").unwrap().remove(0);
        let other = f.db.insert("notes", json!({"content": "other"})).unwrap();
        for (id, by) in [(&hidden.id, "the new chunk"), (&other.id, "another record")] {
            let mut data = f.db.get(id).unwrap().unwrap().data;
            data["_superseded"] = json!(true);
            data["_superseded_by"] = json!(by);
            f.db.update(id, data).unwrap();
        }
        let taken_back = RecordId::new();
        let mut data = f.db.get(&hidden.id).unwrap().unwrap().data;
        data["_superseded_by"] = json!(taken_back.to_string());
        f.db.update(&hidden.id, data).unwrap();
        show_again(&f.db, "notes", &[taken_back]);
        let is_hidden = |id| axil_core::is_superseded_record(&f.db.get(id).unwrap().unwrap());
        assert!(!is_hidden(&hidden.id) && is_hidden(&other.id));
        f.db.delete(&other.id).unwrap();

        f.write("a.md", "Another text altogether.\n");
        f.failures.store(2, Ordering::SeqCst);
        assert_eq!(f.run("notes", |_| ())["files_failed"], 1);
        assert_eq!(f.ids("notes"), before);
        assert_eq!(f.run("notes", |_| ())["files_ingested"], 1);
        assert_eq!(f.ids("notes").len(), 1);
    }

    #[test]
    fn of_two_copies_the_one_recall_shows_stays() {
        let stored = |shown: bool, at: i64, position: usize| Stored {
            id: RecordId::new(),
            index: 0,
            count: 1,
            hash: "h".into(),
            rank: (shown, at, position),
        };
        // The one that isn't superseded, then the newer, then the later in
        // the table; never the one with the greater id.
        for pair in [
            [stored(true, 1, 0), stored(false, 1, 1)],
            [stored(true, 2, 0), stored(true, 1, 1)],
            [stored(true, 1, 1), stored(true, 1, 0)],
        ] {
            let (keep, drop) = (pair[0].id.clone(), pair[1].id.clone());
            let swapped = |mut pair: [Stored; 2]| {
                pair.swap(0, 1);
                pair
            };
            let files = HashMap::from([("p".to_string(), Vec::from(swapped(pair)))]);
            let index = Index { files };
            assert_eq!(index.spare("p", "h"), Some(vec![drop]));
            assert!(index.files["p"].iter().any(|c| c.id == keep));
        }
    }

    /// Only where names ignore case, as on Windows, is the old name still
    /// found. Elsewhere it is simply gone.
    #[test]
    fn a_file_renamed_in_case_only_leaves_its_old_name() {
        let f = Fixture::new(0);
        f.write("Note.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        std::fs::rename(f.root.join("Note.md"), f.root.join("note.md")).unwrap();
        let report = f.run("notes", |o| o.prune = true);
        assert_eq!(
            (&report["files_gone"], &report["gone"]),
            (&json!(1), &json!(["Note.md"]))
        );
        assert_eq!(f.ids("notes").len(), 2);
    }

    #[test]
    fn a_second_run_stores_nothing_again() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.write("b.txt", "Lunch is paid.\n");
        assert_eq!(f.run("notes", |_| ())["chunks_written"], 3);
        let ids = f.ids("notes");
        let again = f.run("notes", |_| ());
        assert_eq!(
            (&again["files_ingested"], &again["files_skipped"]),
            (&json!(0), &json!(2))
        );
        assert_eq!(f.ids("notes"), ids);
        // Nor without the state file.
        std::fs::remove_file(&f.state).unwrap();
        assert_eq!(f.run("notes", |_| ())["files_skipped"], 2);
        assert_eq!(f.ids("notes"), ids);
        // Asked to, it does, in place of what was there.
        assert_eq!(f.run("notes", |o| o.force = true)["files_ingested"], 2);
        let forced = f.ids("notes");
        assert_eq!(forced.len(), 3);
        assert!(forced.iter().all(|id| !ids.contains(id)));
    }

    #[test]
    fn another_table_gets_the_files_too() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        assert_eq!(f.run("policies", |_| ())["files_ingested"], 1);
        assert_eq!(f.ids("policies").len(), 2);
        // Back and forth changes neither.
        assert_eq!(f.run("notes", |_| ())["files_skipped"], 1);
        assert_eq!(f.run("policies", |_| ())["files_skipped"], 1);
        assert_eq!((f.ids("notes").len(), f.ids("policies").len()), (2, 2));
    }

    #[test]
    fn a_state_file_of_a_lost_database_skips_nothing() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        for record in f.db.list("notes").unwrap() {
            f.db.delete(&record.id).unwrap();
        }
        assert_eq!(f.run("notes", |_| ())["files_ingested"], 1);
        assert_eq!(f.ids("notes").len(), 2);
    }

    #[test]
    fn a_file_that_lost_a_chunk_is_stored_whole_again() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        let one = f.db.list("notes").unwrap().remove(0);
        f.db.delete(&one.id).unwrap();
        assert_eq!(f.run("notes", |_| ())["files_ingested"], 1);
        assert_eq!(f.ids("notes").len(), 2);
    }

    #[test]
    fn doubles_and_old_versions_go_and_the_newest_copy_stays() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        // What runs without `--resume` used to do: the same file once more,
        // and an earlier version of it left behind.
        let copies: Vec<Record> = f.db.list("notes").unwrap();
        for copy in &copies {
            f.db.insert("notes", copy.data.clone()).unwrap();
            let mut old = copy.data.clone();
            old["file_hash"] = json!("an earlier version");
            f.db.insert("notes", old).unwrap();
        }
        // Not from a file, so none of its business.
        f.db.insert("notes", json!({"content": "Lunch is paid."}))
            .unwrap();
        assert_eq!(f.ids("notes").len(), 7);
        let report = f.run("notes", |_| ());
        assert_eq!(report["duplicates_removed"], 4, "report: {report}");
        let left = f.ids("notes");
        assert_eq!(left.len(), 3);
        assert!(copies.iter().all(|c| !left.contains(&c.id.to_string())));
        assert_eq!(f.run("notes", |_| ())["duplicates_removed"], 0);
    }

    #[test]
    fn a_changed_file_replaces_its_chunks() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        f.write("a.md", "Only one paragraph now.\n");
        assert_eq!(f.run("notes", |_| ())["files_ingested"], 1);
        let records = f.db.list("notes").unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].data["content"], "Only one paragraph now.");
        // Emptied, it answers nothing any more.
        f.write("a.md", "");
        f.run("notes", |_| ());
        assert!(f.ids("notes").is_empty());
    }

    #[test]
    fn files_that_are_gone_are_reported_and_pruned_only_when_asked() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.write("b.txt", "Lunch is paid.\n");
        f.run("notes", |_| ());
        std::fs::remove_file(f.root.join("b.txt")).unwrap();
        let report = f.run("notes", |_| ());
        assert_eq!(
            (&report["files_gone"], &report["gone"]),
            (&json!(1), &json!(["b.txt"]))
        );
        assert_eq!(f.ids("notes").len(), 3);
        // A file this run's extensions leave out is not gone.
        let only_txt: HashSet<String> = ["txt".to_string()].into();
        let exts: &'static HashSet<String> = Box::leak(Box::new(only_txt));
        f.write("c.txt", "Dinner is paid.\n");
        let report = f.run("notes", |o| {
            o.exts = exts;
            o.prune = true;
        });
        assert_eq!(
            (&report["files_gone"], &report["records_pruned"]),
            (&json!(1), &json!(1))
        );
        assert_eq!(f.ids("notes").len(), 3);
    }

    #[test]
    fn an_empty_folder_prunes_nothing() {
        let f = Fixture::new(0);
        f.write("a.md", TWO_CHUNKS);
        f.run("notes", |_| ());
        std::fs::remove_file(f.root.join("a.md")).unwrap();
        let report = f.run("notes", |o| o.prune = true);
        assert_eq!(
            (&report["files_gone"], &report["records_pruned"]),
            (&json!(1), &json!(0))
        );
        assert_eq!(f.ids("notes").len(), 2);
    }

    #[test]
    fn files_it_cannot_read_are_named() {
        let f = Fixture::new(0);
        f.write("report.pdf", "%PDF-1.4");
        f.write("sales.xlsx", "PK");
        f.write("photo.jpg", "x");
        std::fs::write(f.root.join("latin1.txt"), b"caf\xe9").unwrap();
        let report = f.run("notes", |_| ());
        assert_eq!(report["files_other_kinds"], json!({"pdf": 1, "xlsx": 1}));
        assert_eq!(report["unreadable"], json!(["latin1.txt"]));
    }
}
