//! Index freshness detection — tells agents whether the index is up-to-date.
//!
//! Compares stored content hashes against current files on disk to detect
//! staleness without doing a full re-index. Returns a compact freshness
//! report that agents can use to decide whether to re-index.

use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::Axil;

use crate::indexer::indexer::{
    is_current_format, modified_text, rows_of_files, TABLE_FILES, TABLE_PROJECT,
};
use crate::indexer::proxy::TABLE_CODE_PROXIES;
use crate::indexer::scanner;

/// Freshness status of the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FreshnessStatus {
    /// Index matches disk — no re-index needed.
    Fresh,
    /// A few files changed — incremental re-index recommended.
    Stale,
    /// Many files changed or index is very old — full re-index recommended.
    Outdated,
    /// No index exists yet.
    Missing,
}

impl FreshnessStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Outdated => "outdated",
            Self::Missing => "missing",
        }
    }
}

/// Compact freshness report for agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreshnessReport {
    pub status: FreshnessStatus,
    /// How many files on disk have changed since the index was built.
    pub changed_files: usize,
    /// How many new files exist that aren't in the index.
    pub new_files: usize,
    /// How many indexed files no longer exist on disk.
    pub deleted_files: usize,
    /// Total indexed files.
    pub indexed_files: usize,
    /// Total files currently on disk.
    pub disk_files: usize,
    /// When the index was last built (ISO 8601).
    pub indexed_at: String,
    /// Agent-readable guidance.
    pub recommendation: String,
    /// Total proxy records currently stored.
    pub indexed_proxies: usize,
    /// Proxies whose `path` no longer exists on disk or has changed since
    /// the last index. A non-zero value means the index is drifting and
    /// proxy pointers may be stale.
    pub stale_proxies: usize,
}

/// Check how fresh the index is compared to files on disk.
///
/// This is a fast operation: it lists the project's files, and reads those
/// whose size or time of change isn't the indexed one. It doesn't parse or
/// store anything. Designed to be called at the start of every agent session.
pub fn check_freshness(
    db: &Axil,
    project_root: &Path,
    config: &crate::IndexConfig,
) -> FreshnessReport {
    // Check if index exists
    let projects = db.list(TABLE_PROJECT).unwrap_or_default();
    if projects.is_empty() {
        return FreshnessReport {
            status: FreshnessStatus::Missing,
            changed_files: 0,
            new_files: 0,
            deleted_files: 0,
            indexed_files: 0,
            disk_files: 0,
            indexed_at: String::new(),
            recommendation: "No index found. Run `axil index .` to build one.".to_string(),
            indexed_proxies: 0,
            stale_proxies: 0,
        };
    }

    let indexed_at = projects
        .first()
        .and_then(|p| p.data.get("indexed_at").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();

    let drift = scan_file_drift(db, project_root, config, None);
    let total_drift = drift.changed.len() + drift.new_files.len() + drift.deleted.len();
    let indexed_count = drift.indexed_count;
    let disk_count = drift.disk_count;
    let changed = drift.changed.len();
    let new = drift.new_files.len();
    let deleted = drift.deleted.len();

    let indexed_proxies = db.count(TABLE_CODE_PROXIES).unwrap_or(0);
    let stale_proxies = if total_drift == 0 {
        0
    } else {
        db.list(TABLE_CODE_PROXIES)
            .unwrap_or_default()
            .iter()
            .filter(|p| {
                let path = match p.data.get("path").and_then(|v| v.as_str()) {
                    Some(s) => s,
                    None => return false,
                };
                drift.changed.contains(path) || drift.deleted.contains(path)
            })
            .count()
    };

    // Determine status and recommendation
    let (status, recommendation) = if total_drift == 0 && !is_current_format(&projects, config) {
        (
            FreshnessStatus::Stale,
            "The index is from an older version of Axil or an unfinished run. Run `axil index .` to complete it."
                .to_string(),
        )
    } else if total_drift == 0 {
        (
            FreshnessStatus::Fresh,
            "Index is up-to-date. No action needed.".to_string(),
        )
    } else if total_drift <= 5
        || (indexed_count > 0 && total_drift * 100 / indexed_count.max(1) < 10)
    {
        (
            FreshnessStatus::Stale,
            format!(
                "{total_drift} file(s) changed. Run `axil index .` for incremental update (~instant)."
            ),
        )
    } else {
        (
            FreshnessStatus::Outdated,
            format!(
                "{total_drift} file(s) changed ({changed} modified, {new} new, {deleted} deleted). Run `axil index . --full` to rebuild."
            ),
        )
    };

    FreshnessReport {
        status,
        changed_files: changed,
        new_files: new,
        deleted_files: deleted,
        indexed_files: indexed_count,
        disk_files: disk_count,
        indexed_at,
        recommendation,
        indexed_proxies,
        stale_proxies,
    }
}

/// The directory the code index was last built from, if it still exists.
/// `None` without an index, and for an index built before the root was
/// recorded.
pub fn indexed_root(db: &Axil) -> Option<PathBuf> {
    let projects = db.list(TABLE_PROJECT).ok()?;
    let root = PathBuf::from(projects.first()?.data.get("root")?.as_str()?);
    root.is_dir().then_some(root)
}

/// Return the set of relative file paths that are stale (changed or deleted since indexing).
///
/// Useful for filtering recall/search results to exclude records from stale files.
pub fn stale_file_paths(
    db: &Axil,
    project_root: &Path,
    config: &crate::IndexConfig,
) -> std::collections::HashSet<String> {
    stale_of(scan_file_drift(db, project_root, config, None))
}

/// The paths among `paths` that [`stale_file_paths`] would return. Reads
/// those files alone, so a caller that has its results checks them at a cost
/// that doesn't grow with the project.
pub fn stale_among(
    db: &Axil,
    project_root: &Path,
    config: &crate::IndexConfig,
    paths: &std::collections::HashSet<String>,
) -> std::collections::HashSet<String> {
    if paths.is_empty() {
        return std::collections::HashSet::new();
    }
    stale_of(scan_file_drift(db, project_root, config, Some(paths)))
}

/// The paths among `paths` whose file still holds what the index has of it.
/// Only files that an index run would read are among them, so none outside the
/// project, whatever a database that came with it says.
pub fn unchanged_among(
    db: &Axil,
    project_root: &Path,
    config: &crate::IndexConfig,
    paths: &std::collections::HashSet<String>,
) -> std::collections::HashSet<String> {
    if paths.is_empty() {
        return std::collections::HashSet::new();
    }
    scan_file_drift(db, project_root, config, Some(paths)).unchanged
}

fn stale_of(drift: FileDrift) -> std::collections::HashSet<String> {
    let mut stale = drift.changed;
    stale.extend(drift.new_files);
    stale.extend(drift.deleted);
    stale
}

// ── Shared scan logic ──────────────────────────────────────────────

struct FileDrift {
    unchanged: std::collections::HashSet<String>,
    changed: std::collections::HashSet<String>,
    new_files: std::collections::HashSet<String>,
    deleted: std::collections::HashSet<String>,
    indexed_count: usize,
    disk_count: usize,
}

/// What the index knows about a file.
pub(super) struct IndexedFile {
    pub content_hash: String,
    size_bytes: Option<u64>,
    pub last_modified: String,
    indexed_at: DateTime<Utc>,
}

impl IndexedFile {
    /// From its row, or `None` if that only names the file, as the code graph does.
    pub(super) fn of(row: &crate::Record) -> Option<Self> {
        let text = |field| row.data.get(field).and_then(|v| v.as_str());
        Some(Self {
            content_hash: text("content_hash")?.to_string(),
            size_bytes: row.data.get("size_bytes").and_then(|v| v.as_u64()),
            last_modified: text("last_modified").unwrap_or("").to_string(),
            indexed_at: row.updated_at,
        })
    }

    /// Whether `file` can't have changed since, by its size and time of change:
    /// reading every file takes many seconds in a large project whose files
    /// aren't in memory. Some file systems keep the time in steps of up to two
    /// seconds, so a file indexed right after a change may have had another one
    /// with the same time.
    pub(super) fn is_untouched(&self, file: &scanner::ScannedFile) -> bool {
        let settled = DateTime::parse_from_rfc3339(&self.last_modified)
            .is_ok_and(|modified| self.indexed_at - modified.to_utc() >= TimeDelta::seconds(2));
        settled
            && self.size_bytes == Some(file.size_bytes)
            && self.last_modified == modified_text(file)
    }
}

/// Scan files on disk and compare against stored hashes to find drift: of
/// every file, or with `only` of those, as if the project had no others.
fn scan_file_drift(
    db: &Axil,
    project_root: &Path,
    config: &crate::IndexConfig,
    only: Option<&std::collections::HashSet<String>>,
) -> FileDrift {
    let stored_files = match only {
        None => db.list(TABLE_FILES),
        Some(only) => rows_of_files(db, TABLE_FILES, "path", |path| only.contains(path)),
    };
    let mut indexed: std::collections::HashMap<String, IndexedFile> =
        std::collections::HashMap::new();
    for record in &stored_files.unwrap_or_default() {
        let path = record.data.get("path").and_then(|v| v.as_str());
        if let Some((path, file)) = path.zip(IndexedFile::of(record)) {
            indexed.insert(path.to_string(), file);
        }
    }

    // Freshness is checked on every read, so the files left out for size go
    // unreported here: reporting them is an index run's job.
    let current_files = match only {
        None => scanner::scan_files(project_root, config, Some(db.path())).files,
        Some(only) => {
            scanner::scan_these_files(project_root, config, Some(db.path()), only).files
        }
    };
    let mut unchanged = std::collections::HashSet::new();
    let mut changed = std::collections::HashSet::new();
    let mut new_files = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();

    for file in &current_files {
        seen.insert(file.rel_path.clone());
        let known = indexed.get(&file.rel_path);
        if known.is_some_and(|known| known.is_untouched(file)) {
            unchanged.insert(file.rel_path.clone());
            continue;
        }
        let source = match std::fs::read_to_string(&file.path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let current_hash = crate::indexer::indexer::hash_content(&source);
        match known {
            Some(known) if known.content_hash == current_hash => {
                unchanged.insert(file.rel_path.clone());
            }
            Some(_) => {
                changed.insert(file.rel_path.clone());
            }
            None => {
                new_files.insert(file.rel_path.clone());
            }
        }
    }

    let deleted: std::collections::HashSet<String> = indexed
        .keys()
        .filter(|p| !seen.contains(p.as_str()))
        .cloned()
        .collect();

    FileDrift {
        unchanged,
        changed,
        new_files,
        deleted,
        // A row that only a SCIP ingest made is not of an indexed file.
        indexed_count: indexed.len(),
        disk_count: current_files.len(),
    }
}

/// Convert a freshness report to a compact JSON value.
pub fn freshness_to_json(report: &FreshnessReport) -> Value {
    json!({
        "status": report.status.as_str(),
        "changed_files": report.changed_files,
        "new_files": report.new_files,
        "deleted_files": report.deleted_files,
        "indexed_files": report.indexed_files,
        "disk_files": report.disk_files,
        "indexed_at": report.indexed_at,
        "recommendation": report.recommendation,
        "indexed_proxies": report.indexed_proxies,
        "stale_proxies": report.stale_proxies,
    })
}
