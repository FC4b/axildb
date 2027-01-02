//! Core indexer — orchestrates scanning, parsing, and storage.
//!
//! The `ProjectIndexer` scans a project directory, parses each source file,
//! and stores compact records in an Axil database. It supports both full
//! and incremental re-indexing.

use std::collections::hash_map::{DefaultHasher, Entry};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::TABLE_VECTORS_WAITING;
use crate::{Axil, Direction, Record, RecordId};

use crate::indexer::config_sections::{split_json_sections, split_toml_sections, split_yaml_sections};
use crate::indexer::definitions::{split_owner, Definitions, Match};
use crate::indexer::freshness::IndexedFile;
use crate::indexer::later_vectors::{can_wait, wait_for_vectors};
use crate::indexer::markdown::{section_canonical_id, split_sections};
use crate::indexer::parser::{self, ParsedFile};
use crate::indexer::progress::{IndexProgress, NoopProgress};
use crate::indexer::proxy::{
    build_proxy, proxy_to_record, CodeProxy, ProxyInput, ProxyKind, TABLE_CODE_PROXIES,
};
use crate::indexer::scanner::{self, Language, ProjectType, ScannedFile, SkippedFile};
use crate::indexer::token;
use crate::indexer::word_table::{self, TABLE_WORDS};
use crate::IndexConfig;

// ── Table names ──────────────────────────────────────────────────────

/// The root an index run records, so a later read can check this index's
/// freshness without guessing a directory to walk.
fn recorded_root(root: &Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

pub const TABLE_PROJECT: &str = "_idx_project";

/// The field of a proxy that is found by its words alone and has no vector.
pub(crate) const WORDS_ONLY: &str = "words_only";

/// What an index holds of a file. Raise it with every change to what is taken
/// from a source file: an index of another format is made anew on the next run,
/// and not only for the files that changed since.
const INDEX_FORMAT: u64 = 5;
pub const TABLE_FILES: &str = "_idx_files";
pub const TABLE_MODULES: &str = "_idx_modules";
pub const TABLE_SYMBOLS: &str = "_idx_symbols";
pub const TABLE_DEPS: &str = "_idx_deps";

/// Result of an indexing operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexResult {
    pub indexed_files: usize,
    pub modules: usize,
    pub symbols: usize,
    pub deps: usize,
    pub tables_created: Vec<String>,
    pub tokens_saved_estimate: String,
    /// For incremental: how many files were changed vs unchanged.
    pub changed: Option<usize>,
    pub unchanged: Option<usize>,
    /// Source files left out for exceeding `max_file_size_kb`, largest
    /// first. Not serialized: a caller reports them, e.g. with
    /// [`scanner::skipped_large_warning`].
    #[serde(skip)]
    pub skipped_large: Vec<SkippedFile>,
}

/// Cached navigation metadata for an existing proxy. Stored alongside
/// `proxy_text` so the dedupe path can detect line moves and changed
/// underlying record IDs even when the proxy_text is byte-identical.
struct ExistingProxy {
    record_id: RecordId,
    proxy_text: String,
    line_start: Option<u64>,
    line_end: Option<u64>,
    source_record: Option<String>,
    words_only: bool,
}

/// Whether an index, going by its rows in [`TABLE_PROJECT`], holds what this
/// version, with these settings, takes from a source file. One that an older
/// version made doesn't, nor does one whose last run was cut short.
pub(crate) fn is_current_format(projects: &[Record], config: &IndexConfig) -> bool {
    projects.iter().any(|project| {
        project.data.get("index_format") == Some(&json!(INDEX_FORMAT))
            && project.data.get("index_private") == Some(&json!(config.index_private))
    })
}

/// Whether a JSON file holds settings, whose sections people look for. Others
/// hold data (results, fixtures, translations): their numbers match many
/// questions and answer none.
fn is_settings_json(rel_path: &str) -> bool {
    let path = rel_path.replace('\\', "/");
    let (is_top_level, name) = match path.rsplit_once('/') {
        Some((_, name)) => (false, name),
        None => (true, path.as_str()),
    };
    // Written by package managers, for themselves.
    if matches!(name, "package-lock.json" | "npm-shrinkwrap.json") {
        return false;
    }
    const NAMES: &[&str] = &[
        "package.json",
        "composer.json",
        "jsconfig.json",
        "deno.json",
        "manifest.json",
        "app.json",
        "settings.json",
        "launch.json",
        "tasks.json",
        "project.json",
        "openapi.json",
        "swagger.json",
    ];
    is_top_level
        || NAMES.contains(&name)
        || name.starts_with("tsconfig")
        || name.ends_with(".config.json")
        || name.ends_with(".schema.json")
}

/// Tell apart proxies of one file that have the same id, such as the `new` or
/// `name` of several types: the second and later ones get their number.
/// Otherwise a later run would keep only one of them up to date.
fn number_repeated_id(proxy: &mut CodeProxy, ids_in_file: &mut HashMap<String, usize>) {
    let seen = ids_in_file.entry(proxy.proxy_id.clone()).or_insert(0);
    *seen += 1;
    if *seen > 1 {
        proxy.proxy_id = format!("{}#{seen}", proxy.proxy_id);
    }
}

/// Cache of existing `_idx_code_proxies` rows keyed by `proxy_id`, plus a
/// running set of proxy_ids touched during the current index pass.
///
/// `existing` lets the dedupe path skip the (expensive) `embed_text` +
/// `index_text` calls when both `proxy_text` AND navigation metadata
/// are unchanged. Pure line moves (proxy_text identical, line range
/// shifted) write the row again without a new vector.
/// `touched` records ids emitted during the pass so the post-pass prune
/// loop can drop survivors whose symbol/section was removed.
#[derive(Default)]
struct ProxyDedupCache {
    existing: HashMap<String, ExistingProxy>,
    touched: std::collections::HashSet<String>,
    /// Give unchanged rows their full text again: the run that stored them
    /// was of an older version, which could lose it, or didn't finish.
    write_texts_again: bool,
}

/// A row of [`TABLE_FILES`].
struct StoredFile {
    id: RecordId,
    /// `None` if the file was not indexed, only named by the code graph.
    indexed: Option<IndexedFile>,
}

#[derive(Default)]
struct StoredFiles {
    by_path: HashMap<String, StoredFile>,
    /// Further rows for a file that has one in `by_path`.
    repeated: Vec<RecordId>,
}

impl StoredFiles {
    /// Every row the indexer wrote.
    fn indexed_rows(&self) -> impl Iterator<Item = &RecordId> {
        let indexed = |row: &&StoredFile| row.indexed.is_some();
        let rows = self.by_path.values().filter(indexed).map(|row| &row.id);
        rows.chain(&self.repeated)
    }
}

/// An edge to be made: from, type, to, properties.
type NewEdge = (RecordId, String, RecordId, Value);

/// What a run has ready for the stores. A write waits until it is safe on the
/// disk, and with one per row or edge that was nearly all of the time of a run. So
/// it is collected here and written many at once.
#[derive(Default)]
struct Pending {
    /// Proxies, new or in place of the one there is.
    rows: Vec<Record>,
    /// The text of each of `rows` that is to get a vector.
    to_embed: Vec<(RecordId, String)>,
    edges: Vec<NewEdge>,
    /// Texts of proxies that wait for [`ProjectIndexer::flush_texts`].
    texts: Vec<(RecordId, &'static str, String)>,
}

fn new_edge(from: &RecordId, edge_type: &str, to: &RecordId) -> NewEdge {
    (from.clone(), edge_type.into(), to.clone(), json!({}))
}

/// So many texts the model takes at once.
const EMBED_BATCH: usize = 32;

/// The main project indexer.
pub struct ProjectIndexer<'a> {
    db: &'a Axil,
    config: IndexConfig,
    progress: Box<dyn IndexProgress>,
    pending: Mutex<Pending>,
    vectors_later: bool,
}

impl<'a> ProjectIndexer<'a> {
    pub fn new(db: &'a Axil, config: IndexConfig) -> Self {
        Self {
            db,
            config,
            progress: Box::new(NoopProgress),
            pending: Mutex::default(),
            vectors_later: false,
        }
    }

    /// Leave out what takes nearly all of the time of a first run: the vectors,
    /// for search by meaning. The rows that need one are noted, and
    /// [`later_vectors`](super::later_vectors) makes them. Until none waits, the
    /// code is searched by its words alone. An embedder without a
    /// [`model_identity`](crate::plugin::TextEmbedder::model_identity) makes them
    /// during the run all the same: later nobody could tell it from another.
    pub fn with_vectors_later(mut self) -> Self {
        self.vectors_later = true;
        self
    }

    /// Attach a progress reporter. The CLI uses this for an indicatif
    /// progress bar; library users can pass their own implementation or
    /// leave the default `NoopProgress`.
    pub fn with_progress(mut self, progress: Box<dyn IndexProgress>) -> Self {
        self.progress = progress;
        self
    }

    /// Run a full index of the project at `root`.
    pub fn index_full(&self, root: &Path) -> crate::Result<IndexResult> {
        // What a run that failed left behind.
        *self.pending.lock() = Pending::default();
        let began = Utc::now();
        // Detect project
        let project_type = scanner::detect_project_type(root);
        let project_name = scanner::detect_project_name(root, project_type);

        // Scan files
        let scanner::Scan {
            files,
            skipped_large,
        } = scanner::scan_files(root, &self.config, Some(self.db.path()));
        self.progress.start(files.len());

        // Clear existing index tables
        let stored = self.stored_files()?;
        self.clear_index_tables()?;
        // Without a format it marks a run that isn't through: the next one goes
        // on from here, and doesn't embed again what this one gets done.
        self.db.insert(
            TABLE_PROJECT,
            json!({
                "name": &project_name,
                "root": recorded_root(root),
                "summary": format!("{project_name} — the last index run did not finish"),
            }),
        )?;

        // Parse and index each file
        let done = Mutex::new(0);
        let read = side_by_side(&files, |scanned| {
            let source = std::fs::read_to_string(&scanned.path).ok();
            let read = source.map(|source| {
                let parsed =
                    parser::parse_file(&source, scanned.language, self.config.index_private);
                let row = build_file_record(scanned, &parsed, &source);
                (parsed, row, source)
            });
            self.tell_one_more(&done, scanned);
            read
        });
        let mut file_records = Vec::new();
        let mut all_symbols = Vec::new();
        let mut parsed_files: Vec<(ScannedFile, ParsedFile, String)> = Vec::new();
        let mut file_rows: Vec<Value> = Vec::new();
        let mut total_source_tokens = 0usize;

        let mut total_lines = 0usize;

        for (scanned, read) in files.iter().zip(read) {
            let Some((parsed, row, source)) = read else {
                continue;
            };
            total_source_tokens += token::estimate_tokens(&source);
            total_lines += source.lines().count();
            file_rows.push(row);

            if self.config.symbol_depth != "none" {
                for sym in &parsed.symbols {
                    all_symbols.push((scanned.rel_path.clone(), sym.clone()));
                }
            }
            parsed_files.push((scanned.clone(), parsed, source));
        }
        self.progress.phase("files");
        let ids = self.store_files(&stored, file_rows, began)?;
        let mut file_meta: Vec<(ScannedFile, ParsedFile, String, RecordId)> = Vec::new();
        for ((scanned, parsed, source), id) in parsed_files.into_iter().zip(ids) {
            file_records.push((scanned.rel_path.clone(), id.clone(), parsed.clone()));
            file_meta.push((scanned, parsed, source, id));
        }
        // Rows of files that are gone, or were never to be indexed.
        let current: HashSet<&RecordId> = file_records.iter().map(|(_, id, _)| id).collect();
        let outdated: Vec<RecordId> = stored
            .indexed_rows()
            .filter(|id| !current.contains(id))
            .cloned()
            .collect();
        self.db.delete_internal_batch(&outdated)?;

        // Index modules (group by directory)
        self.progress.phase("modules");
        let module_count = self.index_modules(root, &file_records)?;

        // Create graph edges (module→file, module→module deps)
        self.progress.phase("graph edges");
        self.create_graph_edges(&file_records)?;

        // Index symbols (returning record IDs so proxy creation can attach to them)
        self.progress.phase("symbols");
        let inserted_symbols = self.index_symbols_with_records(&all_symbols)?;
        let symbol_count = inserted_symbols.len();

        // Group inserted symbols back by file path so each file's proxy
        // step can link symbol proxies to their own _idx_symbols record.
        let mut symbols_by_file: HashMap<String, Vec<(parser::ParsedSymbol, RecordId)>> =
            HashMap::new();
        for (file_path, sym, sym_record) in inserted_symbols {
            symbols_by_file
                .entry(file_path)
                .or_default()
                .push((sym, sym_record));
        }
        self.progress.phase("code proxies");
        let definitions = Definitions::read(self.db).unwrap_or_default();
        for (scanned, parsed, source, file_record) in &file_meta {
            let empty: Vec<(parser::ParsedSymbol, RecordId)> = Vec::new();
            let syms = symbols_by_file.get(&scanned.rel_path).unwrap_or(&empty);
            // Full index already wiped `_idx_code_proxies` via clear_index_tables,
            // so no dedup cache is useful here — every proxy is new.
            self.create_file_proxies(
                scanned,
                parsed,
                source,
                file_record,
                syms,
                &project_name,
                &definitions,
                None,
            )?;
            self.flush_if_many()?;
        }
        self.flush_rows()?;
        self.flush_texts()?;

        // Index dependencies
        self.progress.phase("dependencies");
        let dep_count = self.index_dependencies(root, project_type)?;

        // Generate and store project overview
        self.progress.phase("project overview");
        for unfinished in self.db.list(TABLE_PROJECT)? {
            self.db.delete(&unfinished.id)?;
        }
        let run = RecordId::new();
        word_table::write(self.db, &run, None)?;
        self.index_project_overview(
            run,
            root,
            &skipped_large,
            &project_name,
            project_type,
            files.len(),
            total_lines,
            &file_records,
            total_source_tokens,
        )?;

        // Calculate index token total from what we just inserted
        let index_tokens = self.index_tokens();
        let ratio = if index_tokens > 0 {
            total_source_tokens / index_tokens
        } else {
            0
        };

        self.progress.finish();
        Ok(IndexResult {
            indexed_files: file_records.len(),
            modules: module_count,
            symbols: symbol_count,
            deps: dep_count,
            tables_created: vec![
                TABLE_PROJECT.to_string(),
                TABLE_FILES.to_string(),
                TABLE_MODULES.to_string(),
                TABLE_SYMBOLS.to_string(),
                TABLE_DEPS.to_string(),
                TABLE_CODE_PROXIES.to_string(),
            ],
            tokens_saved_estimate: format!("~{ratio}:1 compression ({index_tokens} index tokens vs {total_source_tokens} source tokens)"),
            changed: None,
            unchanged: None,
            skipped_large,
        })
    }

    /// Run an incremental index — only re-index files whose content has changed.
    ///
    /// A file with the size and the time of change that the index has of it counts
    /// as unchanged, unless it was indexed within two seconds of that time. Of any
    /// other, the hash of its content decides. Only changed files are re-parsed and
    /// their records updated. Parent modules and the project overview are
    /// regenerated.
    pub fn index_incremental(&self, root: &Path) -> crate::Result<IndexResult> {
        // What a run that failed left behind.
        *self.pending.lock() = Pending::default();
        let began = Utc::now();
        let project_type = scanner::detect_project_type(root);
        let project_name = scanner::detect_project_name(root, project_type);

        // Scan current files on disk
        let scanner::Scan {
            files: current_files,
            skipped_large,
        } = scanner::scan_files(root, &self.config, Some(self.db.path()));
        self.progress.start(current_files.len());

        let stored = self.stored_files()?;
        let format_is_current = self.stored_format_is_current()?;

        // Determine which files changed
        let mut changed_count = 0usize;
        let mut unchanged_count = 0usize;
        // Cache source strings to avoid double-reads
        let mut changed_sources: Vec<(&ScannedFile, String)> = Vec::new();
        let mut touched: Vec<(RecordId, &ScannedFile)> = Vec::new();

        let look_at = |scanned: &ScannedFile| {
            let row = stored.by_path.get(&scanned.rel_path);
            // One of another format is indexed again, whatever it holds.
            let row = row.filter(|_| format_is_current);
            let known = row.and_then(|row| Some((&row.id, row.indexed.as_ref()?)));
            // Files that aren't in memory take minutes to read in a large project.
            if known.is_some_and(|(_, known)| known.is_untouched(scanned)) {
                return Look::Untouched;
            }
            let Ok(source) = std::fs::read_to_string(&scanned.path) else {
                return Look::Unreadable;
            };
            match known.filter(|(_, known)| known.content_hash == hash_content(&source)) {
                Some((id, _)) => Look::Same(id.clone()),
                None => Look::Changed(source),
            }
        };
        let done = Mutex::new(0);
        let looks = side_by_side(&current_files, |scanned| {
            let look = look_at(scanned);
            self.tell_one_more(&done, scanned);
            look
        });
        for (scanned, look) in current_files.iter().zip(looks) {
            match look {
                Look::Untouched => unchanged_count += 1,
                Look::Same(id) => {
                    touched.push((id, scanned));
                    unchanged_count += 1;
                }
                Look::Changed(source) => {
                    changed_count += 1;
                    changed_sources.push((scanned, source));
                }
                Look::Unreadable => {}
            }
        }

        self.note_new_times(&touched, began)?;

        // Detect deleted files
        let current_paths: std::collections::HashSet<&str> =
            current_files.iter().map(|f| f.rel_path.as_str()).collect();
        let mut outdated: Vec<RecordId> = stored
            .by_path
            .iter()
            .filter(|(path, row)| row.indexed.is_some() && !current_paths.contains(path.as_str()))
            .map(|(_, row)| row.id.clone())
            .collect();
        outdated.extend(stored.repeated.iter().cloned());

        // One that was cut off without files goes on to what comes after them.
        if changed_count == 0 && outdated.is_empty() && format_is_current {
            // No indexed file changed, but the run may still have been made
            // from another root, or found other files too large to index.
            self.refresh_project_record(root, &skipped_large)?;
            word_table::write_if_missing(self.db)?;
            self.progress.finish();
            return Ok(IndexResult {
                indexed_files: 0,
                modules: 0,
                symbols: 0,
                deps: 0,
                tables_created: Vec::new(),
                tokens_saved_estimate: "no changes".to_string(),
                changed: Some(0),
                unchanged: Some(unchanged_count),
                skipped_large,
            });
        }

        // Build a HashSet for O(1) changed-path lookups
        let changed_paths: std::collections::HashSet<&str> = changed_sources
            .iter()
            .map(|(s, _)| s.rel_path.as_str())
            .collect();

        let has_words = word_table::is_current(self.db)?;
        self.mark_unfinished()?;
        self.db.delete_internal_batch(&outdated)?;

        // Delete old symbols for changed/deleted files
        let is_outdated =
            |path: &str| !current_paths.contains(path) || changed_paths.contains(path);
        let outdated = rows_of_files(self.db, TABLE_SYMBOLS, "file", is_outdated)?;
        let outdated: Vec<RecordId> = outdated.into_iter().map(|sym| sym.id).collect();
        self.db.delete_internal_batch(&outdated)?;

        // Snapshot the proxies of these files before regenerating so the dedup
        // cache (below) can skip insert+embed for unchanged proxies: the path is
        // a part of the proxy_id. The post-pass prune loop deletes survivors
        // whose path is gone or whose proxy_id was never re-emitted (i.e. the
        // symbol/section was removed).
        let proxies_before_pass =
            rows_of_files(self.db, TABLE_CODE_PROXIES, "path", is_outdated).unwrap_or_default();

        // Re-index changed files (using cached source strings — no re-read)
        let mut new_symbols = Vec::new();
        let mut parsed_files: Vec<ParsedFile> = Vec::new();
        let mut file_rows: Vec<Value> = Vec::new();
        let parsed = side_by_side(&changed_sources, |(scanned, source)| {
            let parsed = parser::parse_file(source, scanned.language, self.config.index_private);
            let row = build_file_record(scanned, &parsed, source);
            (parsed, row)
        });
        for ((scanned, _), (parsed, row)) in changed_sources.iter().zip(parsed) {
            file_rows.push(row);
            if self.config.symbol_depth != "none" {
                for sym in &parsed.symbols {
                    new_symbols.push((scanned.rel_path.clone(), sym.clone()));
                }
            }
            parsed_files.push(parsed);
        }
        let ids = self.store_files(&stored, file_rows, began)?;
        let changed_meta: Vec<(ScannedFile, ParsedFile, String, RecordId)> = changed_sources
            .iter()
            .zip(parsed_files)
            .zip(ids)
            .map(|(((scanned, source), parsed), id)| {
                ((*scanned).clone(), parsed, source.clone(), id)
            })
            .collect();

        let inserted_symbols = self.index_symbols_with_records(&new_symbols)?;
        let symbol_count = inserted_symbols.len();

        // Recreate proxies for changed files only.
        let mut symbols_by_file: HashMap<String, Vec<(parser::ParsedSymbol, RecordId)>> =
            HashMap::new();
        for (file_path, sym, sym_record) in inserted_symbols {
            symbols_by_file
                .entry(file_path)
                .or_default()
                .push((sym, sym_record));
        }
        let definitions = Definitions::read(self.db).unwrap_or_default();
        let mut dedup = ProxyDedupCache {
            write_texts_again: !format_is_current,
            ..Default::default()
        };
        for row in &proxies_before_pass {
            let pid = match row.data.get("proxy_id").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => continue,
            };
            // The first of several, which older versions made of functions with
            // the same name and signature; the others go below.
            dedup.existing.entry(pid).or_insert_with(|| ExistingProxy {
                record_id: row.id.clone(),
                proxy_text: row
                    .data
                    .get("proxy_text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                line_start: row.data.get("line_start").and_then(|v| v.as_u64()),
                line_end: row.data.get("line_end").and_then(|v| v.as_u64()),
                source_record: row
                    .data
                    .get("source_record")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                words_only: row.data.get(WORDS_ONLY) == Some(&json!(true)),
            });
        }
        for (scanned, parsed, source, file_record) in &changed_meta {
            let empty: Vec<(parser::ParsedSymbol, RecordId)> = Vec::new();
            let syms = symbols_by_file.get(&scanned.rel_path).unwrap_or(&empty);
            self.create_file_proxies(
                scanned,
                parsed,
                source,
                file_record,
                syms,
                &project_name,
                &definitions,
                Some(&mut dedup),
            )?;
            self.flush_if_many()?;
        }
        self.flush_rows()?;
        self.flush_texts()?;
        // Prune proxies whose symbol/section was removed from a changed
        // file, plus all proxies owned by deleted files. Untouched proxies
        // belonging to unchanged files survive — that's the win: we
        // didn't re-embed them, and we don't drop them either.
        let mut outdated: Vec<RecordId> = Vec::new();
        let mut other_words = changed_paths.clone();
        for row in &proxies_before_pass {
            let path = match row.data.get("path").and_then(|v| v.as_str()) {
                Some(p) => p,
                None => continue,
            };
            let pid = row
                .data
                .get("proxy_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let path_dropped = !current_paths.contains(path);
            let path_changed = changed_paths.contains(path);
            let untouched = !dedup.touched.contains(pid);
            let repeated = dedup
                .existing
                .get(pid)
                .is_none_or(|kept| kept.record_id != row.id);
            if path_dropped || (path_changed && (untouched || repeated)) {
                outdated.push(row.id.clone());
                other_words.insert(path);
            }
        }
        self.db.delete_internal_batch(&outdated)?;

        // Clear old graph edges for index tables
        self.clear_graph_edges()?;

        // Regenerate modules from stored record data (no file re-reads)
        self.delete_all(TABLE_MODULES)?;

        let mut all_file_records = self.db.list(TABLE_FILES)?;
        // Not those that only the code graph knows, such as generated files.
        all_file_records.retain(|record| record.data.get("content_hash").is_some());
        let full_records: Vec<(String, RecordId, ParsedFile)> = all_file_records
            .iter()
            .map(|rec| {
                let path = rec
                    .data
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let parsed = reconstruct_parsed_file(&rec.data);
                (path, rec.id.clone(), parsed)
            })
            .collect();

        let module_count = self.index_modules(root, &full_records)?;

        // Recreate graph edges
        self.create_graph_edges(&full_records)?;

        // Regenerate deps and project overview
        self.delete_all(TABLE_DEPS)?;
        let dep_count = self.index_dependencies(root, project_type)?;

        let old_projects = self.db.list(TABLE_PROJECT)?;
        for p in &old_projects {
            self.db.delete(&p.id)?;
        }
        let run = RecordId::new();
        word_table::write(self.db, &run, has_words.then_some(&other_words))?;

        // Compute totals from stored records (no file re-reads)
        let total_lines: usize = all_file_records
            .iter()
            .filter_map(|r| r.data.get("line_count").and_then(|v| v.as_u64()))
            .sum::<u64>() as usize;
        let total_source_tokens: usize = all_file_records
            .iter()
            .filter_map(|r| r.data.get("size_bytes").and_then(|v| v.as_u64()))
            .map(|bytes| (bytes as usize).div_ceil(4)) // same heuristic as estimate_tokens
            .sum();

        self.index_project_overview(
            run,
            root,
            &skipped_large,
            &project_name,
            project_type,
            all_file_records.len(),
            total_lines,
            &full_records,
            total_source_tokens,
        )?;

        let index_tokens = self.index_tokens();
        let ratio = if index_tokens > 0 {
            total_source_tokens / index_tokens
        } else {
            0
        };

        self.progress.finish();
        Ok(IndexResult {
            indexed_files: changed_sources.len(),
            modules: module_count,
            symbols: symbol_count,
            deps: dep_count,
            tables_created: Vec::new(),
            // Disclose the basis the same way the full-index path does, so a
            // re-index's ratio reads as the estimate it is. Source tokens here
            // come from cached `size_bytes` (no file re-read), not a fresh
            // count — the one honest difference from index_full.
            tokens_saved_estimate: format!(
                "~{ratio}:1 compression ({index_tokens} index tokens vs {total_source_tokens} source tokens, from cached sizes)"
            ),
            changed: Some(changed_count),
            unchanged: Some(unchanged_count),
            skipped_large,
        })
    }

    /// Check if an index already exists for this database.
    pub fn has_index(&self) -> bool {
        self.db
            .list(TABLE_PROJECT)
            .map(|r| !r.is_empty())
            .unwrap_or(false)
    }

    // ── Private helpers ──────────────────────────────────────────────

    /// How many tokens the rows of the index have together.
    fn index_tokens(&self) -> usize {
        let tables = [
            TABLE_PROJECT,
            TABLE_FILES,
            TABLE_MODULES,
            TABLE_SYMBOLS,
            TABLE_DEPS,
            TABLE_CODE_PROXIES,
        ];
        let sum = std::cell::Cell::new(0);
        for table in tables {
            // All that is asked of a row is one number, so it isn't parsed if that
            // can be read from its text.
            let others = self.db.storage().list_likely(table, |row| {
                let tokens = only_number(row, "\"tokens\":");
                sum.set(sum.get() + tokens.unwrap_or(0));
                tokens.is_none()
            });
            for row in others.unwrap_or_default() {
                let tokens = row.data.get("tokens").and_then(|v| v.as_u64());
                sum.set(sum.get() + tokens.unwrap_or(0) as usize);
            }
        }
        sum.get()
    }

    /// Update the project record's `root` and `skipped_large` where they
    /// differ from this run's, without rebuilding the overview.
    fn refresh_project_record(
        &self,
        root: &Path,
        skipped_large: &[SkippedFile],
    ) -> crate::Result<()> {
        let Some(record) = self.db.list(TABLE_PROJECT)?.into_iter().next() else {
            return Ok(());
        };
        let mut data = record.data.clone();
        data["root"] = json!(recorded_root(root));
        data["skipped_large"] = json!(skipped_large);
        if data != record.data {
            self.db.update(&record.id, data)?;
        }
        Ok(())
    }

    /// Take the format off the stored index until the run is through. The files
    /// of a run that is cut short count as indexed, so without this the next
    /// one would not look at what they still lack.
    fn mark_unfinished(&self) -> crate::Result<()> {
        for project in self.db.list(TABLE_PROJECT)? {
            let mut data = project.data;
            if let Some(fields) = data.as_object_mut() {
                fields.remove("index_format");
                self.db.update(&project.id, data)?;
            }
        }
        Ok(())
    }

    fn stored_format_is_current(&self) -> crate::Result<bool> {
        Ok(is_current_format(
            &self.db.list(TABLE_PROJECT)?,
            &self.config,
        ))
    }

    /// Remove the rows of an earlier index, but for those of files: see
    /// [`ProjectIndexer::store_files`].
    fn clear_index_tables(&self) -> crate::Result<()> {
        for table in &[
            TABLE_PROJECT,
            TABLE_MODULES,
            TABLE_SYMBOLS,
            TABLE_DEPS,
            TABLE_CODE_PROXIES,
            TABLE_WORDS,
            TABLE_VECTORS_WAITING,
        ] {
            let records = self.db.list(table)?;
            let ids: Vec<RecordId> = records.into_iter().map(|r| r.id).collect();
            self.db.delete_internal_batch(&ids)?;
        }
        Ok(())
    }

    /// The rows there are for files.
    fn stored_files(&self) -> crate::Result<StoredFiles> {
        let mut stored = StoredFiles::default();
        for record in self.db.list(TABLE_FILES)? {
            let Some(path) = record.data.get("path").and_then(|v| v.as_str()) else {
                continue;
            };
            let row = StoredFile {
                id: record.id.clone(),
                indexed: IndexedFile::of(&record),
            };
            match stored.by_path.entry(path.to_string()) {
                Entry::Vacant(entry) => {
                    entry.insert(row);
                }
                // A row that only names the file, from an ingest of the code
                // graph, gives way to an indexed one. The next ingest removes
                // it, once its edges are on the other.
                Entry::Occupied(mut entry) if row.indexed.is_some() => {
                    if entry.get().indexed.is_none() {
                        entry.insert(row);
                    } else {
                        stored.repeated.push(row.id);
                    }
                }
                Entry::Occupied(_) => {}
            }
        }
        Ok(stored)
    }

    /// Tells the progress reporter of a file, one call at a time and counting up.
    fn tell_one_more(&self, done: &Mutex<usize>, file: &ScannedFile) {
        let mut done = done.lock();
        *done += 1;
        self.progress.file_indexed(*done, &file.rel_path);
    }

    /// Keep the new time of files that were written again with the same
    /// content, so that the freshness check needn't read them each time.
    fn note_new_times(
        &self,
        files: &[(RecordId, &ScannedFile)],
        began: DateTime<Utc>,
    ) -> crate::Result<()> {
        let mut rows = Vec::new();
        for (id, scanned) in files {
            if let Some(mut row) = self.db.get(id)? {
                row.data["last_modified"] = json!(modified_text(scanned));
                row.updated_at = began;
                rows.push(row);
            }
        }
        // Only the record: its text and vector are what they were.
        self.db.storage().replace_many(&rows, false)?;
        Ok(())
    }

    /// Store the row of each file, in the place of the one there is, and embed
    /// its summary. Returns the ids of the rows, in order.
    ///
    /// A file keeps its row because others are linked to it: the code graph's
    /// `defined_in` and `imports` edges end there. They would go with the row,
    /// and only the next refresh of the graph would bring them back.
    ///
    /// The rows count as updated when the run `began`, before any file was read: what
    /// changed after that may not be in the index.
    fn store_files(
        &self,
        stored: &StoredFiles,
        files: Vec<Value>,
        began: DateTime<Utc>,
    ) -> crate::Result<Vec<RecordId>> {
        let rows: Vec<Record> = files
            .into_iter()
            .map(|data| {
                let path = data.get("path").and_then(|v| v.as_str());
                let id = path
                    .and_then(|path| stored.by_path.get(path))
                    .map(|row| row.id.clone());
                let mut row = Record::new(TABLE_FILES, data);
                row.id = id.unwrap_or(row.id);
                row.updated_at = began;
                row
            })
            .collect();
        self.db.replace_internal_batch(&rows)?;
        self.embed_summaries(&rows)?;
        Ok(rows.into_iter().map(|row| row.id).collect())
    }

    fn delete_all(&self, table: &str) -> crate::Result<()> {
        let ids: Vec<RecordId> = self.db.list(table)?.into_iter().map(|row| row.id).collect();
        self.db.delete_internal_batch(&ids)?;
        Ok(())
    }

    /// For vector search. Silently skipped without an embedder.
    fn embed_summaries(&self, rows: &[Record]) -> crate::Result<()> {
        let summary = |row: &Record| row.data.get("summary")?.as_str().map(String::from);
        let texts = rows
            .iter()
            .filter_map(|row| Some((row.id.clone(), summary(row)?)));
        self.embed_all(texts.filter(|(_, text)| !text.is_empty()).collect())
    }

    /// Give each record the vector of its text, or note that it needs one. One
    /// that fails has none, as without an embedder.
    fn embed_all(&self, texts: Vec<(RecordId, String)>) -> crate::Result<()> {
        if self.vectors_later && can_wait(self.db) {
            let ids: Vec<RecordId> = texts.into_iter().map(|(id, _)| id).collect();
            return wait_for_vectors(self.db, &ids);
        }
        let entries: Vec<(&RecordId, &str)> =
            texts.iter().map(|(id, text)| (id, text.as_str())).collect();
        for entries in entries.chunks(EMBED_BATCH) {
            if self.db.embed_fields_batch(entries).is_err() {
                for one in entries.chunks(1) {
                    let _ = self.db.embed_fields_batch(one);
                }
            }
        }
        Ok(())
    }

    /// Insert a `CodeProxy` and explicitly embed + FTS-index it.
    ///
    /// `_idx_code_proxies` is an internal table — normal insert hooks skip
    /// it, so we must hand-roll vector embedding (`embed_text`) and FTS
    /// indexing (`index_text`) for `proxy_text`/`path`/`symbol`/`signature`/
    /// `breadcrumb`.
    ///
    /// Consults a `ProxyDedupCache` when present. If an existing proxy
    /// with the same `proxy_id` already has the same `proxy_text`, the
    /// existing `RecordId` is returned and both insert and embed are
    /// skipped — the dominant cost on incremental re-index. The cache's
    /// `touched` set records the id either way so the caller can prune
    /// removed symbols afterwards. A failure to embed is silently ignored
    /// (matches existing `embed_field` style elsewhere in this file). All of it
    /// is written later, by [`Self::flush_rows`] and [`Self::flush_texts`].
    ///
    /// An unchanged proxy with no stored vector (written while the vector
    /// store was unavailable) is deliberately left without one: restoring
    /// code-index vectors changes code-search rankings, so only
    /// `axil heal --embed-internal` adds them, on request.
    ///
    /// `words_only` keeps the proxy out of the vector index: it is found by its
    /// names and words. There can be more private functions than public ones,
    /// embedding is nearly all of the time an index takes, and their vectors
    /// would push public ones out of a search's candidates.
    fn store_proxy_with_dedupe(
        &self,
        proxy: &CodeProxy,
        words_only: bool,
        dedup: Option<&mut ProxyDedupCache>,
    ) -> crate::Result<RecordId> {
        let to_row = || {
            let mut data = proxy_to_record(proxy);
            if words_only {
                data[WORDS_ONLY] = json!(true);
            }
            data
        };
        let embed = |id: &RecordId| {
            if !words_only {
                let text = (id.clone(), proxy.proxy_text.clone());
                self.pending.lock().to_embed.push(text);
            }
        };
        if let Some(cache) = dedup {
            cache.touched.insert(proxy.proxy_id.clone());
            // One that loses its vector starts as a new row: only deleting the
            // old one removes the vector, which the end of the run does.
            if words_only {
                if let Entry::Occupied(old) = cache.existing.entry(proxy.proxy_id.clone()) {
                    if !old.get().words_only {
                        old.remove();
                    }
                }
            }
            if let Some(existing) = cache.existing.get(&proxy.proxy_id) {
                let id = existing.record_id.clone();
                let text_matches = existing.proxy_text == proxy.proxy_text;
                let nav_matches = existing.line_start == proxy.line_start.map(|n| n as u64)
                    && existing.line_end == proxy.line_end.map(|n| n as u64)
                    && existing.source_record.as_deref() == proxy.source_record.as_deref();
                let text_matches = text_matches && existing.words_only == words_only;

                if text_matches && nav_matches {
                    if cache.write_texts_again {
                        self.fts_index_proxy(&id, proxy);
                    }
                    return Ok(id);
                }

                // Refresh storage. When proxy_text is unchanged, skip the
                // expensive embed/FTS pass — only navigation metadata
                // (line_start/line_end/source_record) shifted, e.g. on a
                // pure line move or after the underlying _idx_files /
                // _idx_symbols row got a new RecordId.
                let row = self.db.get(&id)?;
                // Deleted since the run began, with its vector and text.
                let text_matches = text_matches && row.is_some();
                let mut row = row.unwrap_or_else(|| Record::new(TABLE_CODE_PROXIES, json!({})));
                row.id = id.clone();
                row.data = to_row();
                row.updated_at = Utc::now();
                self.pending.lock().rows.push(row);
                if !text_matches {
                    embed(&id);
                }
                if !text_matches || cache.write_texts_again {
                    self.fts_index_proxy(&id, proxy);
                }
                cache.existing.insert(
                    proxy.proxy_id.clone(),
                    ExistingProxy {
                        record_id: id.clone(),
                        proxy_text: proxy.proxy_text.clone(),
                        line_start: proxy.line_start.map(|n| n as u64),
                        line_end: proxy.line_end.map(|n| n as u64),
                        source_record: proxy.source_record.clone(),
                        words_only,
                    },
                );
                return Ok(id);
            }
        }
        let row = Record::new(TABLE_CODE_PROXIES, to_row());
        let id = row.id.clone();
        self.pending.lock().rows.push(row);
        embed(&id);
        self.fts_index_proxy(&id, proxy);
        Ok(id)
    }

    /// Write what is collected if it is worth a write: as much as the model takes
    /// at once, or as many rows as take about as long as the write itself.
    fn flush_if_many(&self) -> crate::Result<()> {
        let is_much = {
            let pending = self.pending.lock();
            let embeds = !self.vectors_later
                && self.db.has_embedder()
                && pending.to_embed.len() >= EMBED_BATCH;
            embeds || pending.rows.len() >= 1_000 || pending.edges.len() >= 10_000
        };
        if is_much {
            self.flush_rows()?;
        }
        Ok(())
    }

    /// Write the proxies collected so far, with their vectors and edges.
    fn flush_rows(&self) -> crate::Result<()> {
        let (rows, to_embed, edges) = {
            let mut pending = self.pending.lock();
            (
                std::mem::take(&mut pending.rows),
                std::mem::take(&mut pending.to_embed),
                std::mem::take(&mut pending.edges),
            )
        };
        // The vectors first, or the note of them. When a run is cut off here, the
        // next one makes these rows anew. The other way round it would find rows
        // without a vector, and leave them so.
        self.embed_all(to_embed)?;
        // Only the records: the texts follow, and a row that keeps its text keeps
        // its vector.
        self.db.storage().replace_many(&rows, false)?;
        self.relate_all(edges);
        Ok(())
    }

    /// Make edges between records that are there. Silently skipped without a graph.
    fn relate_all(&self, mut edges: Vec<NewEdge>) {
        let Some(graph) = self.db.graph_index_ref() else {
            return;
        };
        if let Some(limit) = graph.edge_limit() {
            edges.truncate(limit.saturating_sub(graph.edge_count()));
        }
        if graph.relate_batch(edges.clone()).is_err() {
            // One that can't be made costs no other.
            for (from, edge_type, to, props) in edges {
                let _ = graph.relate(from, &edge_type, to, props);
            }
        }
    }

    /// Take out the edges that are there: a row that a run keeps still has its
    /// own, and the graph would take each a second time.
    fn retain_new(&self, edges: &mut Vec<NewEdge>) {
        let Some(graph) = self.db.graph_index_ref() else {
            return;
        };
        let mut known: HashMap<RecordId, HashSet<(String, RecordId)>> = HashMap::new();
        edges.retain(|(from, edge_type, to, _)| {
            let known = known.entry(from.clone()).or_insert_with(|| {
                let edges = graph.edges(from.clone(), None, Direction::Out);
                let edges = edges.unwrap_or_default().into_iter();
                edges.map(|edge| (edge.edge_type, edge.to)).collect()
            });
            !known.contains(&(edge_type.clone(), to.clone()))
        });
    }

    fn fts_index_proxy(&self, id: &RecordId, proxy: &CodeProxy) {
        let fields = [
            ("proxy_text", Some(&proxy.proxy_text)),
            ("path", Some(&proxy.path)),
            ("symbol", proxy.symbol.as_ref()),
            ("signature", proxy.signature.as_ref()),
            ("breadcrumb", Some(&proxy.breadcrumb)),
            ("canonical_id", proxy.canonical_id.as_ref()),
        ];
        let texts = fields
            .into_iter()
            .filter_map(|(field, text)| Some((id.clone(), field, text?.clone())));
        self.pending.lock().texts.extend(texts);
    }

    /// Write the texts collected so far to the full-text index: one commit per
    /// field, where a commit per text would be most of the time of a run.
    fn flush_texts(&self) -> crate::Result<()> {
        let texts = std::mem::take(&mut self.pending.lock().texts);
        // Older versions also wrote the other fields of a changed row.
        let rows: HashSet<&RecordId> = texts.iter().map(|(id, _, _)| id).collect();
        self.db
            .remove_texts(&rows.into_iter().cloned().collect::<Vec<_>>())?;
        let mut by_field: BTreeMap<&str, Vec<(&RecordId, &str)>> = BTreeMap::new();
        for (id, field, text) in &texts {
            by_field.entry(field).or_default().push((id, text));
        }
        for (field, entries) in by_field {
            self.db.index_text_batch(field, &entries)?;
        }
        Ok(())
    }

    /// Build proxies for a single file: one file proxy + N symbol proxies
    /// + (for markdown) one section proxy per heading. Inserts each through
    /// `store_proxy` so embedding and FTS happen consistently.
    ///
    /// Also wires graph edges between proxies that share a path
    /// (`same_file`) when the graph plugin is loaded — silently skipped
    /// otherwise. `tests` edges are best-effort by symbol-name
    /// convention (`test_<name>` / `it_<name>` / `<name>_test`).
    #[allow(clippy::too_many_arguments)]
    fn create_file_proxies(
        &self,
        scanned: &ScannedFile,
        parsed: &ParsedFile,
        source: &str,
        file_record: &RecordId,
        inserted_symbols: &[(parser::ParsedSymbol, RecordId)],
        project_name: &str,
        definitions: &Definitions,
        dedup: Option<&mut ProxyDedupCache>,
    ) -> crate::Result<usize> {
        if scanned.language == Language::Json && !is_settings_json(&scanned.rel_path) {
            return Ok(0);
        }
        let mut count = 0usize;
        let module = std::path::Path::new(&scanned.rel_path)
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("")
            .to_string();
        let language = scanned.language.as_str();
        let line_count = source.lines().count();

        // Inserted proxy ids for this file — used by the same_file/tests
        // edge pass after all per-file proxies are in.
        // (symbol_name, proxy_id)
        let mut symbol_proxy_ids: Vec<(String, RecordId)> = Vec::new();
        // Private ones hang on the file alone, not on each other.
        let mut private_proxy_ids: Vec<RecordId> = Vec::new();

        // ── File proxy ───────────────────────────────────────────────
        let file_proxy = build_proxy(ProxyInput {
            kind: ProxyKind::File,
            project: Some(project_name),
            module: if module.is_empty() {
                None
            } else {
                Some(&module)
            },
            path: &scanned.rel_path,
            language: Some(language),
            symbol: None,
            signature: None,
            line_start: Some(1),
            line_end: Some(line_count.max(1)),
            canonical_id: None,
            summary: Some(parsed.summary.as_str()),
            doc: parsed.module_doc.as_deref(),
            imports: &parsed.imports,
            exports: &parsed.exports,
            key_types: &parsed.key_types,
            heading_path: None,
            source_record: Some(&file_record.to_string()),
            token_budget: 0,
        });
        // Reborrow the optional cache so each store call can take a mutable
        // borrow without giving up the outer Option. Needed because
        // `Option<&mut T>` doesn't implement Copy.
        let mut dedup = dedup;
        let has_earlier = dedup.is_some();
        let mut ids_in_file: HashMap<String, usize> = HashMap::new();
        let file_proxy_id =
            self.store_proxy_with_dedupe(&file_proxy, false, dedup.as_deref_mut())?;
        count += 1;

        // ── Symbol proxies ───────────────────────────────────────────
        let places: Vec<(&str, Option<usize>)> = inserted_symbols
            .iter()
            .map(|(sym, _)| (sym.name.as_str(), Some(sym.line)))
            .collect();
        let found = definitions.find_all(&scanned.rel_path, &places, &HashSet::new());
        for ((sym, sym_record), found) in inserted_symbols.iter().zip(found) {
            let definition = match found {
                Match::One(definition) => Some(definition),
                Match::None | Match::Ambiguous => None,
            };
            let canonical = definition.map(|d| d.canonical_id.as_str());
            // Its first line is not used: it can be that of the comment above.
            let line_end = definition.and_then(|d| d.end_of(sym.line));
            let mut proxy = build_proxy(ProxyInput {
                kind: ProxyKind::Symbol,
                project: Some(project_name),
                module: if module.is_empty() {
                    None
                } else {
                    Some(&module)
                },
                path: &scanned.rel_path,
                language: Some(language),
                symbol: Some(sym.name.as_str()),
                signature: Some(sym.signature.as_str()),
                line_start: Some(sym.line),
                line_end,
                canonical_id: canonical,
                summary: None,
                doc: sym.doc.as_deref(),
                imports: &[],
                exports: &[],
                key_types: &[],
                heading_path: None,
                source_record: Some(&sym_record.to_string()),
                token_budget: 0,
            });
            number_repeated_id(&mut proxy, &mut ids_in_file);
            let private = parser::is_private(sym, parsed, scanned.language);
            let pid = self.store_proxy_with_dedupe(&proxy, private, dedup.as_deref_mut())?;
            if private {
                private_proxy_ids.push(pid);
            } else {
                symbol_proxy_ids.push((sym.name.clone(), pid));
            }
            count += 1;
        }

        // ── Section proxies ────────────────────────────
        // Markdown headings (P0) + TOML/JSON top-level sections (P1).
        let sections: Vec<crate::indexer::markdown::ParsedSection> = match scanned.language {
            Language::Markdown => split_sections(source),
            Language::Toml => split_toml_sections(source),
            Language::Json => split_json_sections(source),
            Language::Yaml => split_yaml_sections(source),
            _ => Vec::new(),
        };
        for section in &sections {
            let canonical = section_canonical_id(&scanned.rel_path, &section.heading_path);
            let mut proxy = build_proxy(ProxyInput {
                kind: ProxyKind::Section,
                project: Some(project_name),
                module: if module.is_empty() {
                    None
                } else {
                    Some(&module)
                },
                path: &scanned.rel_path,
                language: Some(language),
                symbol: Some(section.heading.as_str()),
                signature: None,
                line_start: Some(section.line_start),
                line_end: Some(section.line_end),
                canonical_id: Some(canonical.as_str()),
                summary: None,
                doc: Some(section.body.as_str()),
                imports: &[],
                exports: &[],
                key_types: &[],
                heading_path: Some(&section.heading_path),
                source_record: Some(&file_record.to_string()),
                token_budget: 0,
            });
            number_repeated_id(&mut proxy, &mut ids_in_file);
            self.store_proxy_with_dedupe(&proxy, false, dedup.as_deref_mut())?;
            count += 1;
        }

        // The file proxy gets one `same_file` edge per symbol (linear);
        // recall traverses from a symbol hit back to its siblings via the
        // file hub. Symbol-to-symbol pair edges are O(N²) per file, so
        // generated/macro-expanded files (200+ symbols) get capped at
        // MAX_PAIR_SYMBOLS_PER_FILE pair edges; above the cap the
        // file-proxy hub keeps the graph still useful (one extra hop).
        const MAX_PAIR_SYMBOLS_PER_FILE: usize = 32; // ≈ 496 pair edges max
        let mut edges: Vec<NewEdge> = Vec::new();
        if self.db.has_graph_index() {
            let public = symbol_proxy_ids.iter().map(|(_, pid)| pid);
            for pid in public.chain(&private_proxy_ids) {
                edges.push(new_edge(&file_proxy_id, "same_file", pid));
            }
            if symbol_proxy_ids.len() <= MAX_PAIR_SYMBOLS_PER_FILE {
                for (i, (_, a)) in symbol_proxy_ids.iter().enumerate() {
                    for (_, b) in symbol_proxy_ids.iter().skip(i + 1) {
                        edges.push(new_edge(a, "same_file", b));
                    }
                }
            }
        }

        // Emit `tests` edges from test-symbol proxies to their inferred
        // target symbol proxy. Heuristic: when the path looks like a test
        // file or the symbol name starts with `test_` / `it_`, strip the
        // prefix and look up a sibling symbol proxy by name in this file.
        // Cross-file resolution is left for the SCIP graph layer.
        if self.db.has_graph_index() && looks_like_test_path(&scanned.rel_path) {
            // `None` for a name that several have.
            let mut by_name: HashMap<&str, Option<&RecordId>> = HashMap::new();
            for (name, pid) in &symbol_proxy_ids {
                let of_name = by_name.entry(split_owner(name).1);
                of_name.and_modify(|one| *one = None).or_insert(Some(pid));
            }
            for (sym_name, pid) in &symbol_proxy_ids {
                if let Some(target) = test_target_name(split_owner(sym_name).1) {
                    if let Some(Some(target_pid)) = by_name.get(target) {
                        if *target_pid != pid {
                            edges.push(new_edge(pid, "tests", target_pid));
                        }
                    }
                }
            }
        }
        if has_earlier {
            self.retain_new(&mut edges);
        }
        self.pending.lock().edges.extend(edges);

        Ok(count)
    }

    fn index_modules(
        &self,
        _root: &Path,
        file_records: &[(String, RecordId, ParsedFile)],
    ) -> crate::Result<usize> {
        // Group files by parent directory
        let mut dir_files: HashMap<String, Vec<&(String, RecordId, ParsedFile)>> = HashMap::new();

        for entry in file_records {
            let dir = Path::new(&entry.0)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            dir_files.entry(dir).or_default().push(entry);
        }

        // Most imports stand in many files, and each has to be looked for in the
        // names of all directories.
        let mut names_directory: HashMap<&str, bool> = HashMap::new();
        let mut modules: Vec<Value> = Vec::new();
        for (dir_path, entries) in &dir_files {
            let module_name = Path::new(dir_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(dir_path)
                .to_string();

            // Aggregate file summaries for module summary
            let file_names: Vec<&str> = entries
                .iter()
                .map(|(path, _, _)| {
                    Path::new(path.as_str())
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(path)
                })
                .collect();

            let summaries: Vec<&str> = entries
                .iter()
                .map(|(_, _, parsed)| parsed.summary.as_str())
                .filter(|s| *s != "no summary available")
                .collect();
            let max_chars = self.config.max_module_summary_tokens * 4;

            let module_summary = if summaries.is_empty() {
                format!("{} files", entries.len())
            } else {
                combine_summaries(&summaries, max_chars)
            };

            // The same summary from confident file summaries only. `summary`
            // itself stays as it was (it is embedded and keyword-scored), so
            // agent-facing views read this one instead: all fallbacks means
            // the module is tagged low-confidence, a mix gets its own
            // `confident_summary`.
            let confident: Vec<&str> = entries
                .iter()
                .filter(|(_, _, parsed)| !parsed.summary_low_confidence)
                .map(|(_, _, parsed)| parsed.summary.as_str())
                .filter(|s| !parser::is_fallback_summary(s))
                .collect();
            let confident_summary = (!confident.is_empty())
                .then(|| combine_summaries(&confident, max_chars))
                .filter(|c| *c != module_summary);

            // Collect public API across files
            let public_api: Vec<String> = entries
                .iter()
                .flat_map(|(_, _, parsed)| parsed.exports.iter().cloned())
                .take(20)
                .collect();

            // Internal deps (other module dirs referenced in imports)
            let internal_deps: Vec<String> = entries
                .iter()
                .flat_map(|(_, _, parsed)| parsed.imports.iter())
                .filter(|imp| {
                    // Check if import matches another module directory
                    let is_in_one = || dir_files.keys().any(|d| d.contains(imp.as_str()));
                    *names_directory.entry(imp).or_insert_with(is_in_one)
                })
                .cloned()
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();

            // External deps
            let external_deps: Vec<String> = entries
                .iter()
                .flat_map(|(_, _, parsed)| parsed.imports.iter().cloned())
                .filter(|imp| !internal_deps.contains(imp))
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .take(10)
                .collect();

            let mut module_data = json!({
                "path": format!("{dir_path}/"),
                "name": module_name,
                "summary": module_summary,
                "files": file_names,
                "public_api": public_api,
                "internal_deps": internal_deps,
                "external_deps": external_deps,
                "tokens": token::estimate_json_tokens(&json!({"summary": &module_summary})),
            });
            if confident.is_empty() {
                module_data["summary_low_confidence"] = json!(true);
            } else if let Some(c) = confident_summary {
                module_data["confident_summary"] = json!(c);
            }

            modules.push(module_data);
        }

        let rows = self.db.insert_batch(TABLE_MODULES, modules)?;
        self.embed_summaries(&rows)?;
        Ok(rows.len())
    }

    /// Insert one `_idx_symbols` record per parsed symbol and return the
    /// inserted record IDs alongside their parsed symbol. structural proxy
    /// creation needs the record IDs so symbol proxies can point at their
    /// `_idx_symbols` source record without a second discovery pass.
    fn index_symbols_with_records(
        &self,
        symbols: &[(String, parser::ParsedSymbol)],
    ) -> crate::Result<Vec<(String, parser::ParsedSymbol, RecordId)>> {
        let mut rows = Vec::with_capacity(symbols.len());
        for (file_path, sym) in symbols {
            rows.push(json!({
                "name": sym.name,
                "kind": sym.kind.as_str(),
                "file": file_path,
                "line": sym.line,
                "signature": sym.signature,
                "doc": sym.doc,
                "tokens": token::estimate_tokens(
                    &format!("{} {} {}", sym.name, sym.signature, sym.doc.as_deref().unwrap_or(""))
                ),
            }));
        }
        let rows = self.db.insert_batch(TABLE_SYMBOLS, rows)?;
        let symbols = symbols.iter().cloned().zip(rows);
        Ok(symbols
            .map(|((file, sym), row)| (file, sym, row.id))
            .collect())
    }

    /// Create graph edges: module →contains→ file, module →depends_on→ module.
    /// Silently skips if no graph plugin is loaded.
    fn create_graph_edges(
        &self,
        file_records: &[(String, RecordId, ParsedFile)],
    ) -> crate::Result<()> {
        if !self.db.has_graph_index() {
            return Ok(());
        }

        // Build path→id map for files
        let file_id_map: HashMap<String, &RecordId> = file_records
            .iter()
            .map(|(path, id, _)| (path.clone(), id))
            .collect();

        let modules = self.db.list(TABLE_MODULES)?;

        // Build module name→id map for exact dependency matching
        let module_name_map: HashMap<String, RecordId> = modules
            .iter()
            .filter_map(|m| {
                let name = m.data.get("name").and_then(|v| v.as_str())?.to_string();
                Some((name, m.id.clone()))
            })
            .collect();

        let mut edges: Vec<NewEdge> = Vec::new();
        // module →contains→ file
        for module in &modules {
            let module_path = match module.data.get("path").and_then(|v| v.as_str()) {
                Some(p) => p,
                None => continue,
            };

            if let Some(files) = module.data.get("files").and_then(|v| v.as_array()) {
                for file_name in files {
                    if let Some(name) = file_name.as_str() {
                        // For root-level modules (path="/"), files have no directory prefix
                        let file_path = if module_path == "/" {
                            name.to_string()
                        } else {
                            format!("{}{}", module_path, name)
                        };
                        if let Some(file_id) = file_id_map.get(&file_path) {
                            edges.push(new_edge(&module.id, "contains", file_id));
                        }
                    }
                }
            }

            // module →depends_on→ module (via internal_deps, exact name match)
            if let Some(deps) = module.data.get("internal_deps").and_then(|v| v.as_array()) {
                for dep in deps {
                    if let Some(dep_name) = dep.as_str() {
                        if let Some(target_id) = module_name_map.get(dep_name) {
                            if *target_id != module.id {
                                edges.push(new_edge(&module.id, "depends_on", target_id));
                            }
                        }
                    }
                }
            }
        }

        self.relate_all(edges);
        Ok(())
    }

    /// Remove graph edges created by the indexer.
    /// Used during incremental re-indexing before recreating edges.
    fn clear_graph_edges(&self) -> crate::Result<()> {
        let Some(graph) = self.db.graph_index_ref() else {
            return Ok(());
        };

        // Remove edges originating from module records
        let mut outdated: Vec<RecordId> = Vec::new();
        for module in self.db.list(TABLE_MODULES)? {
            if let Ok(edges) = self.db.edges(&module.id, None, crate::Direction::Out) {
                outdated.extend(edges.into_iter().map(|edge| edge.id));
            }
        }
        let _ = graph.unrelate_batch(&outdated);
        Ok(())
    }

    fn index_dependencies(
        &self,
        root: &Path,
        project_type: ProjectType,
    ) -> crate::Result<usize> {
        let deps = parse_dependencies(root, project_type);
        Ok(self.db.insert_batch(TABLE_DEPS, deps)?.len())
    }

    #[allow(clippy::too_many_arguments)]
    fn index_project_overview(
        &self,
        id: RecordId,
        root: &Path,
        skipped_large: &[SkippedFile],
        name: &str,
        project_type: ProjectType,
        file_count: usize,
        total_lines: usize,
        file_records: &[(String, RecordId, ParsedFile)],
        total_source_tokens: usize,
    ) -> crate::Result<()> {
        // Detect tech stack from imports
        let mut tech_stack: Vec<String> = Vec::new();
        let mut all_imports: HashMap<String, usize> = HashMap::new();
        for (_, _, parsed) in file_records {
            for imp in &parsed.imports {
                *all_imports.entry(imp.clone()).or_default() += 1;
            }
        }
        let mut sorted_imports: Vec<_> = all_imports.into_iter().collect();
        sorted_imports.sort_by(|a, b| b.1.cmp(&a.1));
        for (imp, _) in sorted_imports.iter().take(10) {
            if ![
                "std", "crate", "self", "super", "os", "sys", "path", "io", "fs",
            ]
            .contains(&imp.as_str())
            {
                tech_stack.push(imp.clone());
            }
        }

        // Detect modules
        let mut module_names: Vec<String> = Vec::new();
        let modules = self.db.list(TABLE_MODULES)?;
        for m in &modules {
            if let Some(name) = m.data.get("name").and_then(|v| v.as_str()) {
                module_names.push(name.to_string());
            }
        }

        // Detect entry points
        let entry_points: Vec<String> = file_records
            .iter()
            .filter(|(path, _, _)| {
                path.ends_with("main.rs")
                    || path.ends_with("main.py")
                    || path.ends_with("index.ts")
                    || path.ends_with("index.js")
                    || path.ends_with("app.ts")
                    || path.ends_with("app.py")
                    || path.ends_with("main.go")
                    || path.ends_with("lib.rs")
            })
            .map(|(path, _, _)| path.clone())
            .collect();

        // Detect conventions
        let mut conventions = serde_json::Map::new();

        // Error handling convention
        let has_thiserror = file_records
            .iter()
            .any(|(_, _, p)| p.patterns.contains(&"error_handling".to_string()));
        if has_thiserror {
            conventions.insert("error_handling".to_string(), json!("thiserror"));
        }

        // Testing convention
        let has_tests = file_records
            .iter()
            .any(|(_, _, p)| p.patterns.contains(&"tests".to_string()));
        if has_tests {
            conventions.insert("testing".to_string(), json!("inline tests detected"));
        }

        let project_data = json!({
            "name": name,
            "type": project_type.as_str(),
            "root": recorded_root(root),
            // Kept so a run nobody watched (an automatic re-index) still
            // leaves a trace: `axil index-stats` lists them.
            "skipped_large": skipped_large,
            "summary": format!(
                "{name} — {type} project with {files} files, {modules} modules",
                name = name,
                type = project_type.as_str(),
                files = file_count,
                modules = module_names.len(),
            ),
            "tech_stack": tech_stack,
            "entry_points": entry_points,
            "modules": module_names,
            "file_count": file_count,
            "line_count": total_lines,
            "total_source_tokens": total_source_tokens,
            "conventions": Value::Object(conventions),
            "indexed_at": Utc::now().to_rfc3339(),
            "index_format": INDEX_FORMAT,
            "index_private": self.config.index_private,
            "tokens": token::estimate_tokens(&format!(
                "{name} {type} {tech}",
                name = name,
                type = project_type.as_str(),
                tech = tech_stack.join(" "),
            )),
        });

        // The text first: with this row the run is through, and what it still
        // lacked then would stay so.
        let mut overview = Record::new(TABLE_PROJECT, project_data);
        overview.id = id;
        self.embed_summaries(std::slice::from_ref(&overview))?;
        self.db.insert_preserving(overview)?;
        Ok(())
    }
}

// ── Dependency parsing ────────────────────────────────────────────────

fn parse_dependencies(root: &Path, project_type: ProjectType) -> Vec<Value> {
    match project_type {
        ProjectType::Rust => parse_cargo_deps(root),
        ProjectType::TypeScript | ProjectType::JavaScript => parse_npm_deps(root),
        ProjectType::Python => parse_python_deps(root),
        _ => Vec::new(),
    }
}

fn parse_cargo_deps(root: &Path) -> Vec<Value> {
    let cargo_path = root.join("Cargo.toml");
    let contents = match std::fs::read_to_string(&cargo_path) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let parsed: toml::Table = match contents.parse() {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };

    let mut deps = Vec::new();

    // Check [dependencies], [workspace.dependencies], [dev-dependencies]
    let dep_tables = [("dependencies", "direct"), ("dev-dependencies", "dev")];

    for (table_name, kind) in &dep_tables {
        if let Some(dep_table) = parsed.get(*table_name).and_then(|v| v.as_table()) {
            for (name, value) in dep_table {
                let version = match value {
                    toml::Value::String(v) => v.clone(),
                    toml::Value::Table(t) => t
                        .get("version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("*")
                        .to_string(),
                    _ => "*".to_string(),
                };

                // Skip path dependencies (workspace members)
                if let toml::Value::Table(t) = value {
                    if t.contains_key("path") {
                        continue;
                    }
                }

                deps.push(json!({
                    "name": name,
                    "version": version,
                    "kind": kind,
                    "purpose": infer_dep_purpose(name),
                }));
            }
        }
    }

    // Workspace dependencies
    if let Some(ws) = parsed.get("workspace").and_then(|v| v.as_table()) {
        if let Some(ws_deps) = ws.get("dependencies").and_then(|v| v.as_table()) {
            for (name, value) in ws_deps {
                let version = match value {
                    toml::Value::String(v) => v.clone(),
                    toml::Value::Table(t) => t
                        .get("version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("*")
                        .to_string(),
                    _ => "*".to_string(),
                };
                if let toml::Value::Table(t) = value {
                    if t.contains_key("path") {
                        continue;
                    }
                }
                if !deps
                    .iter()
                    .any(|d| d.get("name").and_then(|v| v.as_str()) == Some(name))
                {
                    deps.push(json!({
                        "name": name,
                        "version": version,
                        "kind": "workspace",
                        "purpose": infer_dep_purpose(name),
                    }));
                }
            }
        }
    }

    deps
}

fn parse_npm_deps(root: &Path) -> Vec<Value> {
    let pkg_path = root.join("package.json");
    let contents = match std::fs::read_to_string(&pkg_path) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let parsed: Value = match serde_json::from_str(&contents) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let mut deps = Vec::new();

    for (section, kind) in &[("dependencies", "direct"), ("devDependencies", "dev")] {
        if let Some(dep_obj) = parsed.get(*section).and_then(|v| v.as_object()) {
            for (name, version) in dep_obj {
                deps.push(json!({
                    "name": name,
                    "version": version.as_str().unwrap_or("*"),
                    "kind": kind,
                    "purpose": infer_dep_purpose(name),
                }));
            }
        }
    }

    deps
}

fn parse_python_deps(root: &Path) -> Vec<Value> {
    let mut deps = Vec::new();

    // Try pyproject.toml first
    if let Ok(contents) = std::fs::read_to_string(root.join("pyproject.toml")) {
        if let Ok(parsed) = contents.parse::<toml::Table>() {
            if let Some(project) = parsed.get("project").and_then(|v| v.as_table()) {
                if let Some(dep_list) = project.get("dependencies").and_then(|v| v.as_array()) {
                    for dep in dep_list {
                        if let Some(dep_str) = dep.as_str() {
                            let name = dep_str
                                .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                                .next()
                                .unwrap_or(dep_str)
                                .to_string();
                            deps.push(json!({
                                "name": name,
                                "version": dep_str,
                                "kind": "direct",
                                "purpose": infer_dep_purpose(&name),
                            }));
                        }
                    }
                }
            }
        }
    }

    // Fallback: requirements.txt
    if deps.is_empty() {
        if let Ok(contents) = std::fs::read_to_string(root.join("requirements.txt")) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let name = line
                    .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                    .next()
                    .unwrap_or(line)
                    .to_string();
                deps.push(json!({
                    "name": name,
                    "version": line,
                    "kind": "direct",
                    "purpose": infer_dep_purpose(&name),
                }));
            }
        }
    }

    deps
}

/// Best-effort purpose inference for common dependencies.
fn infer_dep_purpose(name: &str) -> &'static str {
    match name {
        // Rust
        "serde" | "serde_json" => "serialization",
        "tokio" | "async-std" => "async runtime",
        "actix-web" | "axum" | "warp" | "rocket" => "web framework",
        "sqlx" | "diesel" | "sea-orm" | "rusqlite" => "database",
        "thiserror" | "anyhow" | "eyre" => "error handling",
        "clap" | "structopt" => "CLI framework",
        "tracing" | "log" | "env_logger" => "logging",
        "reqwest" | "hyper" => "HTTP client",
        "chrono" | "time" => "date/time",
        "regex" => "regular expressions",
        "redb" => "embedded database",
        "tantivy" => "full-text search",
        // JS/TS
        "react" | "react-dom" => "UI framework",
        "next" => "fullstack framework",
        "express" | "fastify" | "koa" => "web framework",
        "prisma" | "typeorm" | "drizzle-orm" => "ORM/database",
        "typescript" => "type system",
        "jest" | "vitest" | "mocha" => "testing",
        "tailwindcss" => "CSS framework",
        "zod" | "yup" | "joi" => "validation",
        // Python
        "fastapi" | "flask" | "django" => "web framework",
        "pydantic" => "validation",
        "pytest" => "testing",
        "sqlalchemy" => "ORM/database",
        "numpy" | "pandas" => "data science",
        "requests" | "httpx" => "HTTP client",
        _ => "",
    }
}

/// Deduplicate `summaries`, join them into sentences, and cut the result to
/// `max_chars` bytes at a sentence boundary when there is one. The cut
/// floors to a char boundary first: doc comments carry em dashes and
/// arrows, and slicing through one panics.
fn combine_summaries(summaries: &[&str], max_chars: usize) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for s in summaries {
        if !unique.contains(s) {
            unique.push(s);
        }
    }
    let combined = unique.join(". ");
    if combined.len() <= max_chars {
        return combined;
    }
    let mut cut = max_chars;
    while !combined.is_char_boundary(cut) {
        cut -= 1;
    }
    let truncated = &combined[..cut];
    match truncated.rfind(". ") {
        Some(pos) => format!("{}.", &truncated[..pos]),
        None => format!("{truncated}..."),
    }
}

/// The rows of `table` whose `field` is the path of a file that `wanted` accepts.
/// Of the others most aren't even parsed: a large project has hundreds of thousands
/// of rows, and what is asked is mostly about a few files.
pub(super) fn rows_of_files(
    db: &Axil,
    table: &str,
    field: &str,
    wanted: impl Fn(&str) -> bool,
) -> crate::Result<Vec<Record>> {
    let key = format!("\"{field}\":");
    let is_likely = |row: &str| {
        row.match_indices(&key).any(|(at, key)| {
            let value = &row[at + key.len()..];
            let mut value = serde_json::Deserializer::from_str(value).into_iter::<String>();
            value
                .next()
                .is_some_and(|path| path.is_ok_and(|path| wanted(&path)))
        })
    };
    let mut rows = db.storage().list_likely(table, is_likely)?;
    rows.retain(|row| {
        let path = row.data.get(field).and_then(|v| v.as_str());
        path.is_some_and(&wanted)
    });
    Ok(rows)
}

/// The number that follows `key` in `text`, if `key` stands there once.
fn only_number(text: &str, key: &str) -> Option<usize> {
    let (_, after) = text.split_once(key)?;
    if after.contains(key) {
        return None;
    }
    let end = after.find(|c: char| !c.is_ascii_digit())?;
    after[..end].parse().ok()
}

/// When a file was last changed, as its record has it: as exact as the file
/// system keeps it.
pub(crate) fn modified_text(scanned: &ScannedFile) -> String {
    scanned
        .modified
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| {
            chrono::DateTime::from_timestamp(d.as_secs() as i64, d.subsec_nanos())
                .unwrap_or_default()
                .to_rfc3339()
        })
        .unwrap_or_default()
}

/// What an incremental run finds out about a file.
enum Look {
    /// Size and time are those of the index, so it wasn't read.
    Untouched,
    /// It holds what the index has of it, in this row.
    Same(RecordId),
    Changed(String),
    Unreadable,
}

/// What `look` makes of each of `items`, in their order. Half of the processor's
/// threads work on it: one alone mostly waits for the files to open, which takes
/// minutes in a large project.
fn side_by_side<I: Sync, T: Send>(items: &[I], look: impl Fn(&I) -> T + Sync) -> Vec<T> {
    let threads = scanner::half_of_the_threads();
    let next = AtomicUsize::new(0);
    let looks = Mutex::new(Vec::with_capacity(items.len()));
    let work = || loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(item) = items.get(i) else {
            break;
        };
        let look = look(item);
        looks.lock().push((i, look));
    };
    std::thread::scope(|scope| {
        for _ in 1..threads.min(items.len()) {
            scope.spawn(work);
        }
        work();
    });
    let mut looks = looks.into_inner();
    looks.sort_unstable_by_key(|(i, _)| *i);
    looks.into_iter().map(|(_, look)| look).collect()
}

/// Build the JSON data for a file record.
fn build_file_record(scanned: &ScannedFile, parsed: &ParsedFile, source: &str) -> Value {
    let line_count = source.lines().count();
    let mut record = json!({
        "path": scanned.rel_path,
        "language": scanned.language.as_str(),
        "size_bytes": scanned.size_bytes,
        "line_count": line_count,
        "summary": parsed.summary,
        "exports": parsed.exports,
        "imports": parsed.imports,
        "key_types": parsed.key_types,
        "patterns": parsed.patterns,
        "complexity": complexity_label(line_count, parsed.symbols.len()),
        "last_modified": modified_text(scanned),
        "content_hash": hash_content(source),
        "tokens": token::estimate_json_tokens(&json!({"summary": &parsed.summary})),
    });
    if parsed.summary_low_confidence {
        record["summary_low_confidence"] = json!(true);
    }
    record
}

/// Reconstruct a lightweight ParsedFile from stored record JSON.
/// Used during incremental re-indexing to avoid re-reading source files.
fn reconstruct_parsed_file(data: &Value) -> ParsedFile {
    let get_string_array = |key: &str| -> Vec<String> {
        data.get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };

    let summary = data
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // Records indexed before the tag existed: judge by the summary's shape.
    let summary_low_confidence = data
        .get("summary_low_confidence")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| parser::is_fallback_summary(&summary));
    ParsedFile {
        summary,
        summary_low_confidence,
        exports: get_string_array("exports"),
        imports: get_string_array("imports"),
        key_types: get_string_array("key_types"),
        patterns: get_string_array("patterns"),
        symbols: Vec::new(), // Symbols are stored separately in _idx_symbols
        module_doc: None,
    }
}

/// Compute a fast content hash for change detection.
pub fn hash_content(content: &str) -> String {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Heuristic: a path is a test file when any path component is one of
/// `tests`, `test`, `__tests__`, `spec`, or the basename contains the
/// `test`/`spec` token (e.g. `auth_test.rs`, `auth.spec.ts`).
pub(crate) fn looks_like_test_path(rel_path: &str) -> bool {
    let lower = rel_path.to_lowercase();
    let path = std::path::Path::new(&lower);
    for component in path.components() {
        if let Some(s) = component.as_os_str().to_str() {
            if matches!(s, "tests" | "test" | "__tests__" | "spec" | "specs") {
                return true;
            }
        }
    }
    let basename = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if basename.contains("_test")
        || basename.contains("_spec")
        || basename.contains(".test")
        || basename.contains(".spec")
    {
        return true;
    }
    if basename.starts_with("test_")
        || basename.starts_with("spec_")
        || basename.ends_with("_test")
        || basename.ends_with("_spec")
    {
        return true;
    }
    false
}

/// Heuristic: peel a conventional test prefix/suffix off `name` and
/// return the inferred target symbol name. Returns `None` when the
/// symbol does not look like a test.
pub(crate) fn test_target_name(name: &str) -> Option<&str> {
    if let Some(rest) = name.strip_prefix("test_") {
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    if let Some(rest) = name.strip_prefix("it_") {
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    if let Some(rest) = name.strip_suffix("_test") {
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    None
}

fn complexity_label(line_count: usize, symbol_count: usize) -> &'static str {
    if line_count < 50 && symbol_count < 5 {
        "low"
    } else if line_count < 200 && symbol_count < 15 {
        "medium"
    } else {
        "high"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complexity_labels() {
        assert_eq!(complexity_label(10, 2), "low");
        assert_eq!(complexity_label(100, 10), "medium");
        assert_eq!(complexity_label(500, 30), "high");
    }

    #[test]
    fn what_is_looked_at_side_by_side_stays_in_order() {
        for many in [0, 1, 3, 500] {
            let items: Vec<usize> = (0..many).collect();
            let looks = side_by_side(&items, |item| {
                // The first ones take longest.
                std::thread::sleep(std::time::Duration::from_micros(200 / (*item as u64 + 1)));
                item * 2
            });
            assert_eq!(looks, items.iter().map(|item| item * 2).collect::<Vec<_>>());
        }
    }

    #[test]
    fn rows_are_found_by_their_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("test.axil")).build().unwrap();
        let mut rows = vec![json!({ "file": "a.rs", "signature": "fn a()" })];
        rows.push(json!({ "file": "b \"ö\".rs", "doc": "\"file\": \"a.rs\"" }));
        rows.push(json!({ "about": { "file": "a.rs" }, "file": "c.rs" }));
        rows.push(json!({ "about": "a.rs" }));
        db.insert_batch(TABLE_SYMBOLS, rows).unwrap();
        let of = |wanted: &str| {
            let rows = rows_of_files(&db, TABLE_SYMBOLS, "file", |path| path == wanted);
            let rows = rows
                .unwrap()
                .into_iter()
                .map(|row| row.data["file"].clone());
            rows.collect::<Vec<_>>()
        };
        for name in ["a.rs", "b \"ö\".rs", "c.rs"] {
            assert_eq!(of(name), [name]);
        }
        assert!(of("d.rs").is_empty());
        let all = rows_of_files(&db, TABLE_SYMBOLS, "file", |_| true).unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn a_number_is_read_from_the_text_of_a_row() {
        let key = "\"tokens\":";
        assert_eq!(only_number(r#"{"tokens":12,"x":3}"#, key), Some(12));
        for text in [
            r#"{"x":3}"#,
            r#"{"tokens":12,"more":{"tokens":3}}"#,
            r#"{"tokens":-1}"#,
            r#"{"tokens":"a"}"#,
        ] {
            assert_eq!(only_number(text, key), None, "{text}");
        }
    }

    #[test]
    fn the_tokens_of_all_rows_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("test.axil")).build().unwrap();
        let rows = [
            json!({ "tokens": 5 }),
            json!({ "tokens": 7, "more": { "tokens": 1 } }),
            json!({ "name": "none" }),
        ];
        db.insert_batch(TABLE_SYMBOLS, rows.to_vec()).unwrap();
        db.insert_batch(TABLE_DEPS, vec![json!({ "tokens": 30 })])
            .unwrap();
        let indexer = ProjectIndexer::new(&db, IndexConfig::default());
        assert_eq!(indexer.index_tokens(), 42);
    }

    #[test]
    fn infer_common_deps() {
        assert_eq!(infer_dep_purpose("serde"), "serialization");
        assert_eq!(infer_dep_purpose("tokio"), "async runtime");
        assert_eq!(infer_dep_purpose("react"), "UI framework");
        assert_eq!(infer_dep_purpose("obscure_crate"), "");
    }

    #[test]
    fn looks_like_test_path_recognizes_common_layouts() {
        assert!(looks_like_test_path("tests/foo.rs"));
        assert!(looks_like_test_path("crate/tests/integration.rs"));
        assert!(looks_like_test_path("src/auth_test.rs"));
        assert!(looks_like_test_path("src/auth.test.ts"));
        assert!(looks_like_test_path("src/auth.spec.ts"));
        assert!(looks_like_test_path("__tests__/login.js"));
        assert!(looks_like_test_path("spec/login_spec.rb"));
        // `_spec` basename suffix outside a `spec/` directory should
        // also count — e.g. RSpec files placed under app/ or src/.
        assert!(looks_like_test_path("src/login_spec.rb"));
        assert!(looks_like_test_path("app/models/user_spec.rb"));

        assert!(!looks_like_test_path("src/lib.rs"));
        assert!(!looks_like_test_path("src/auth/login.ts"));
        assert!(!looks_like_test_path("crates/axil-core/src/db.rs"));
    }

    #[test]
    fn test_target_name_strips_conventional_affixes() {
        assert_eq!(test_target_name("test_login"), Some("login"));
        assert_eq!(test_target_name("it_login"), Some("login"));
        assert_eq!(test_target_name("login_test"), Some("login"));

        // Empty residue isn't a target.
        assert_eq!(test_target_name("test_"), None);
        assert_eq!(test_target_name("_test"), None);
        // Plain names without an affix aren't tests.
        assert_eq!(test_target_name("login"), None);
        assert_eq!(test_target_name("validate"), None);
    }

    #[test]
    fn combine_summaries_cuts_on_a_char_boundary() {
        // Byte 10 falls inside the em dash; the cut must floor, not panic.
        let s = combine_summaries(&["abcdefghi— tail text"], 10);
        assert_eq!(s, "abcdefghi...");
        let s = combine_summaries(&["One — two", "One — two", "Three"], 1000);
        assert_eq!(s, "One — two. Three", "duplicates are dropped");
    }

    #[test]
    fn the_project_record_keeps_the_root_and_the_files_left_out() {
        let db_dir = tempfile::tempdir().unwrap();
        let db = Axil::open(db_dir.path().join("t.axil")).build().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("small.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.path().join("big.rs"), "// pad\n".repeat(300)).unwrap();
        let mut config = IndexConfig::default();
        config.max_file_size_kb = 1;

        let result = ProjectIndexer::new(&db, config)
            .index_full(root.path())
            .unwrap();
        assert_eq!(result.skipped_large.len(), 1);

        let project = &db.list(TABLE_PROJECT).unwrap()[0].data;
        let canonical = std::fs::canonicalize(root.path()).unwrap();
        assert_eq!(project["root"], canonical.to_string_lossy().as_ref());
        assert_eq!(
            project["skipped_large"],
            json!([{"path": "big.rs", "size_bytes": 2100}])
        );
        assert_eq!(
            crate::indexer::freshness::indexed_root(&db).as_deref(),
            Some(canonical.as_path())
        );
        let stats = crate::indexer::recall::stats(&db, None, None).unwrap();
        assert_eq!(stats["index"]["skipped_large"][0]["path"], "big.rs");
    }

    /// An incremental run that changes no indexed file still records the
    /// root it ran from and the files it left out for size now.
    #[test]
    fn an_unchanged_incremental_run_refreshes_root_and_skipped_files() {
        let db_dir = tempfile::tempdir().unwrap();
        let db = Axil::open(db_dir.path().join("t.axil")).build().unwrap();
        let mut config = IndexConfig::default();
        config.max_file_size_kb = 1;
        let indexer = ProjectIndexer::new(&db, config);
        let project = || db.list(TABLE_PROJECT).unwrap()[0].data.clone();

        let first = tempfile::tempdir().unwrap();
        std::fs::write(first.path().join("small.rs"), "fn a() {}\n").unwrap();
        let big = first.path().join("big.rs");
        std::fs::write(&big, "// pad\n".repeat(300)).unwrap();
        indexer.index_full(first.path()).unwrap();
        assert_eq!(project()["skipped_large"][0]["path"], "big.rs");

        // The oversized file goes away; nothing indexed changes.
        std::fs::remove_file(&big).unwrap();
        let result = indexer.index_incremental(first.path()).unwrap();
        assert_eq!(result.changed, Some(0));
        assert_eq!(project()["skipped_large"], json!([]));

        // Another one appears.
        std::fs::write(first.path().join("huge.rs"), "// pad\n".repeat(400)).unwrap();
        indexer.index_incremental(first.path()).unwrap();
        assert_eq!(project()["skipped_large"][0]["path"], "huge.rs");

        // The same tree at a new root.
        let second = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(first.path()).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), second.path().join(entry.file_name())).unwrap();
        }
        let result = indexer.index_incremental(second.path()).unwrap();
        assert_eq!(result.changed, Some(0));
        let canonical = std::fs::canonicalize(second.path()).unwrap();
        assert_eq!(project()["root"], canonical.to_string_lossy().as_ref());
    }

    #[test]
    fn fallback_summaries_are_tagged_on_files_and_modules() {
        let db_dir = tempfile::tempdir().unwrap();
        let db = Axil::open(db_dir.path().join("t.axil")).build().unwrap();
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        let only_filler = root.path().join("scripts");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&only_filler).unwrap();
        std::fs::write(
            src.join("auth.rs"),
            "//! JWT auth middleware — validates tokens.\n\nfn check() {}\n",
        )
        .unwrap();
        std::fs::write(src.join("glue.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        std::fs::write(only_filler.join("run.rs"), "fn main() {}\n").unwrap();

        ProjectIndexer::new(&db, IndexConfig::default())
            .index_full(root.path())
            .unwrap();

        let files = db.list(TABLE_FILES).unwrap();
        let file = |name: &str| {
            files
                .iter()
                .find(|f| f.data["path"].as_str().unwrap().ends_with(name))
                .unwrap_or_else(|| panic!("{name} indexed"))
        };
        assert_eq!(file("glue.rs").data["summary"], "2 lines of Rust code");
        assert_eq!(file("glue.rs").data["summary_low_confidence"], true);
        assert!(file("auth.rs").data.get("summary_low_confidence").is_none());

        let modules = db.list(TABLE_MODULES).unwrap();
        let module = |dir: &str| {
            modules
                .iter()
                .find(|m| m.data["path"].as_str().unwrap().ends_with(dir))
                .unwrap_or_else(|| panic!("{dir} module"))
        };
        // The stored summary is unchanged; the confident view drops filler.
        let src_mod = &module("src/").data;
        assert!(src_mod["summary"]
            .as_str()
            .unwrap()
            .contains("2 lines of Rust code"));
        assert_eq!(
            parser::confident_summary(src_mod).as_deref(),
            Some("JWT auth middleware — validates tokens")
        );
        let filler_mod = &module("scripts/").data;
        assert_eq!(filler_mod["summary_low_confidence"], true);
        assert_eq!(parser::confident_summary(filler_mod), None);

        // An incremental pass rebuilds modules from stored file records and
        // keeps the tags.
        ProjectIndexer::new(&db, IndexConfig::default())
            .index_incremental(root.path())
            .unwrap();
        let modules = db.list(TABLE_MODULES).unwrap();
        let rebuilt = modules
            .iter()
            .find(|m| m.data["path"].as_str().unwrap().ends_with("scripts/"))
            .unwrap();
        assert_eq!(rebuilt.data["summary_low_confidence"], true);
    }
}
