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
    /// Whether a chunk is hidden by a record this table doesn't hold, as an
    /// interrupted run leaves it; see [`show_again`].
    orphans: bool,
}

impl Index {
    /// Read what `table` holds from earlier ingests.
    pub(crate) fn load(db: &Axil, table: &str) -> Result<Self> {
        let mut files: HashMap<String, Vec<Stored>> = HashMap::new();
        let mut orphans = false;
        let records = db.list(table)?;
        let ids: HashSet<String> = records.iter().map(|r| r.id.to_string()).collect();
        for (position, record) in records.into_iter().enumerate() {
            let text = |key: &str| record.data.get(key).and_then(Value::as_str);
            let number = |key: &str| record.data.get(key).and_then(Value::as_u64);
            if text("source") != Some(SOURCE) {
                continue;
            }
            let Some(path) = text("abs_path") else {
                continue;
            };
            orphans |= text("_superseded_by").is_some_and(|by| !ids.contains(by));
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
        Ok(Self { files, orphans })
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
    /// `--exclude` leaves out. `emptied` are the files that have no text now.
    fn gone(&self, root: &Path, emptied: &HashSet<String>) -> Vec<String> {
        let mut gone: Vec<String> = self
            .files
            .keys()
            .filter(|p| {
                let path = Path::new(p);
                match path.canonicalize() {
                    // Where names ignore case, a file renamed from `Note.md`
                    // to `note.md` is still found by its old name. The old
                    // chunks are all there is of it until it is stored under
                    // the new one.
                    Ok(real) => {
                        let name = real.display().to_string();
                        real != path
                            && real.starts_with(root)
                            && name.to_lowercase() == p.to_lowercase()
                            && (self.whole(&name) || emptied.contains(&name))
                    }
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound && path.starts_with(root),
                }
            })
            .cloned()
            .collect();
        gone.sort();
        gone
    }

    /// Whether some version of `path` is stored whole.
    fn whole(&self, path: &str) -> bool {
        let stored = self.files.get(path).map_or(&[][..], |s| s);
        stored.iter().any(|c| self.spare(path, &c.hash).is_some())
    }

    /// Whether any chunk of `path` is stored.
    pub(crate) fn has(&self, path: &Path) -> bool {
        self.files.contains_key(&path.display().to_string())
    }
}

/// Nanoseconds since the epoch and size, to tell that a file wasn't touched.
fn stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((u64::try_from(since.as_nanos()).ok()?, meta.len()))
}

/// The hash the state file remembers for a file with this stamp.
fn remembered(state: &Map<String, Value>, key: &str, stamp: Option<(u64, u64)>) -> Option<String> {
    let entry = state.get(key)?;
    let (modified, size) = stamp?;
    // The size too: some file systems keep the time only to a second or two.
    let same = entry.get("mtime").and_then(Value::as_u64) == Some(modified)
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

/// Delete `ids`, add them to `removed`, and count those that were there.
fn delete_all(db: &Axil, ids: &[RecordId], removed: &mut HashSet<String>) -> usize {
    removed.extend(ids.iter().map(|id| id.to_string()));
    ids.iter()
        .filter(|id| db.delete(id).unwrap_or(false))
        .count()
}

/// What storing one file came to.
enum Outcome {
    Stored(Vec<Stored>),
    /// The error, and the ids to take back: an incomplete file would answer
    /// from the part that got in.
    Failed(String, Vec<RecordId>),
}

/// Store the chunks of one file, up to the first that fails.
fn store_file(db: &Axil, options: &Options, path: &Path, chunks: &[String], hash: &str) -> Outcome {
    let rel = path.strip_prefix(options.root).unwrap_or(path);
    let mut stored: Vec<Stored> = Vec::with_capacity(chunks.len());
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
        // failure hand the id back with the others.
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
                let error = format!("chunk {} of {}: {e}", index + 1, chunks.len());
                let ids = stored.into_iter().map(|c| c.id).chain([id]).collect();
                return Outcome::Failed(error, ids);
            }
        }
    }
    Outcome::Stored(stored)
}

/// Let recall find the records again that were hidden by one that is gone.
///
/// Each insert hides the older records that look nearly the same: the earlier
/// version of a chunk, but also the same paragraph in another file. Once the
/// chunk that hid them is taken back, replaced or pruned, neither would
/// answer, and the next compaction would delete the hidden one for good.
/// `removed` are the ids this run deleted. Chunks of files are shown again
/// whoever deleted the record that hid them, which covers a run that was
/// interrupted; what else the table holds is left alone.
fn show_again(db: &Axil, table: &str, removed: &HashSet<String>) {
    for record in db.list(table).unwrap_or_default() {
        let text = |key: &str| record.data.get(key).and_then(Value::as_str);
        let Some(hidden_by) = text("_superseded_by") else {
            continue;
        };
        let is_missing =
            || RecordId::from_string(hidden_by).is_ok_and(|id| matches!(db.get(&id), Ok(None)));
        if !removed.contains(hidden_by) && !(text("source") == Some(SOURCE) && is_missing()) {
            continue;
        }
        let mut data = record.data;
        if let Some(fields) = data.as_object_mut() {
            fields.remove("_superseded");
            fields.remove("_superseded_by");
        }
        // The record is written before the index hooks run, so a failing one
        // doesn't keep it hidden.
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
    let mut emptied: HashSet<String> = HashSet::new();
    let mut removed: HashSet<String> = HashSet::new();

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
                spare_removed += delete_all(db, &spare, &mut removed);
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
            Outcome::Failed(error, ids) => {
                delete_all(db, &ids, &mut removed);
                failed += 1;
                state.remove(&key);
                out.status(&format!(
                    "[ingest] {} FAILED at {error} — will retry on the next run",
                    rel.display(),
                ));
                continue;
            }
        };
        let replaced = delete_all(db, &prior, &mut removed);
        index.forget(&key, &prior);
        if stored.is_empty() {
            state.remove(&key);
            emptied.insert(key);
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

    let gone = index.gone(options.root, &emptied);
    let gone_records: usize = gone.iter().map(|p| index.files[p].len()).sum();
    let mut pruned = 0usize;
    if options.prune && !gone.is_empty() {
        if candidates.any_file {
            for path in &gone {
                let ids: Vec<RecordId> = index.files[path].iter().map(|c| c.id.clone()).collect();
                pruned += delete_all(db, &ids, &mut removed);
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

    // With nothing to store or prune, the database may be open without the
    // embedding model, and then an update would drop the vectors of a record's
    // pieces.
    if !removed.is_empty() || (index.orphans && (total > 0 || options.prune)) {
        show_again(db, options.table, &removed);
        index.orphans = false;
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
        "mtime": stamp.map(|(modified, _)| modified),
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
        f.write("a.md", "Another text altogether.\n");
        f.failures.store(2, Ordering::SeqCst);
        assert_eq!(f.run("notes", |_| ())["files_failed"], 1);
        assert_eq!(f.ids("notes"), before);
        assert_eq!(f.run("notes", |_| ())["files_ingested"], 1);
        assert_eq!(f.ids("notes").len(), 1);
    }

    #[test]
    fn what_a_deleted_chunk_hid_is_shown_again() {
        let f = Fixture::new(0);
        let hide = |id: &RecordId, by: &RecordId| {
            let mut data = f.db.get(id).unwrap().unwrap().data;
            data["_superseded"] = json!(true);
            data["_superseded_by"] = json!(by.to_string());
            f.db.update(id, data).unwrap();
        };
        let is_hidden =
            |id: &RecordId| axil_core::is_superseded_record(&f.db.get(id).unwrap().unwrap());
        let chunk_of = |name: &str| {
            let path = json!(f.root.join(name).display().to_string());
            let mut all = f.db.list("notes").unwrap();
            all.retain(|r| r.data["abs_path"] == path);
            all.remove(0).id
        };
        let own = |text: &str| f.db.insert("notes", json!({"content": text})).unwrap().id;
        f.write("a.md", "The same paragraph.\n");
        f.write("b.md", "The same paragraph!\n");
        f.run("notes", |_| ());
        let (a, b) = (chunk_of("a.md"), chunk_of("b.md"));
        let (note, old_note, kept_note) = (own("a note"), own("an old one"), own("the later one"));
        // As the inserts would have marked them.
        hide(&a, &b);
        hide(&note, &b);
        hide(&old_note, &kept_note);
        f.run("notes", |_| ());
        assert!(is_hidden(&a) && is_hidden(&note), "b.md is still there");

        // The file that hid them changes, or is pruned.
        f.write("b.md", "Something else altogether now.\n");
        f.run("notes", |_| ());
        assert!(!is_hidden(&a) && !is_hidden(&note) && is_hidden(&old_note));
        hide(&a, &chunk_of("b.md"));
        std::fs::remove_file(f.root.join("b.md")).unwrap();
        f.run("notes", |o| o.prune = true);
        assert!(!is_hidden(&a) && is_hidden(&old_note));

        // An interrupted run left one chunk of a finer cut, which hid the
        // whole one; and another was interrupted after deleting such a chunk.
        let mut part = f.db.get(&a).unwrap().unwrap().data;
        part["chunk_count"] = json!(2);
        hide(&a, &f.db.insert("notes", part).unwrap().id);
        assert_eq!(f.run("notes", |_| ())["duplicates_removed"], 1);
        assert!(!is_hidden(&a));
        hide(&a, &RecordId::new());
        // What hid a record that is not from a file is not known here.
        hide(&note, &RecordId::new());
        f.run("notes", |_| ());
        assert!(!is_hidden(&a) && is_hidden(&note));
        // Pruning again finishes it too, when no file matches any more.
        hide(&a, &RecordId::new());
        let none: &'static HashSet<String> = Box::leak(Box::default());
        f.run("notes", |o| o.exts = none);
        assert!(is_hidden(&a), "the model may not be loaded");
        f.run("notes", |o| {
            o.exts = none;
            o.prune = true;
        });
        assert!(!is_hidden(&a));
        assert_eq!(chunk_of("a.md"), a);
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
            let index = Index {
                files,
                orphans: false,
            };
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

    /// The old chunks of such a file stay until it is stored under its new
    /// name: not while this run leaves it out, nor when storing it fails.
    #[test]
    fn a_file_renamed_in_case_only_keeps_its_text_until_stored_again() {
        let f = Fixture::new(0);
        f.write("Note.md", TWO_CHUNKS);
        f.write("b.txt", "Lunch is paid.\n");
        f.run("notes", |_| ());
        std::fs::rename(f.root.join("Note.md"), f.root.join("note.md")).unwrap();
        if !f.root.join("Note.md").exists() {
            return; // names differ by case here, so it is like any other rename
        }
        let before = f.ids("notes");
        let only_txt: HashSet<String> = ["txt".to_string()].into();
        let exts: &'static HashSet<String> = Box::leak(Box::new(only_txt));
        let report = f.run("notes", |o| {
            o.exts = exts;
            o.prune = true;
        });
        assert_eq!(report["files_gone"], 0, "report: {report}");
        f.failures.store(2, Ordering::SeqCst);
        let report = f.run("notes", |o| o.prune = true);
        assert_eq!(
            (&report["files_failed"], &report["records_pruned"]),
            (&json!(1), &json!(0))
        );
        assert_eq!(f.ids("notes"), before);
        // Emptied, it has no text under either name.
        f.write("note.md", "");
        assert_eq!(f.run("notes", |o| o.prune = true)["records_pruned"], 2);
        assert_eq!(f.ids("notes").len(), 1);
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
