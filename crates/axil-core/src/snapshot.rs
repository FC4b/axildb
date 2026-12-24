//! Data versioning and snapshots.
//!
//! File-copy based snapshots of the database file and its `.vec`, `.graph`,
//! `.ts` and `.fts` companions. Named vector spaces (`.vec.<space>`) are not
//! covered. Supports create, list, and restore operations.
//!
//! **Deprecated.** These helpers are unwired (no CLI/MCP surface routes through
//! them) and duplicate the `branch` API, which already takes a point-in-time
//! copy of every `.axil*` file (`axil branch create` / [`crate::branch_create`]).
//! Prefer the branch API; the snapshot functions below are slated for removal in
//! a future major version. Both share the same consistency caveat — a copy taken
//! while a writer is mid-commit may be torn, so quiesce writers first.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Metadata for a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMeta {
    /// Snapshot identifier (timestamp-based).
    pub id: String,
    /// When the snapshot was created.
    pub created_at: DateTime<Utc>,
    /// Optional human-readable label.
    pub label: String,
    /// Total size of all files in bytes.
    pub total_bytes: u64,
    /// Number of files in the snapshot.
    pub file_count: usize,
    /// Per-file SHA-256 checksums.
    pub checksums: BTreeMap<String, String>,
}

/// Create a snapshot of the database file and its companions (see the module
/// docs for which).
///
/// Copies them into a timestamped subdirectory under `<db_path>.snapshots/`.
#[deprecated(
    note = "unwired and redundant with the branch API (`axil branch create` / \
            `crate::branch_create` also copy every `.axil*` file); use that \
            instead. Slated for removal in a future major version."
)]
pub fn create_snapshot(db_path: &Path, label: &str) -> io::Result<SnapshotMeta> {
    let now = Utc::now();
    let id = now.format("%Y%m%d_%H%M%S").to_string();

    let snapshot_dir = snapshots_dir(db_path).join(&id);
    fs::create_dir_all(&snapshot_dir)?;

    // Find all companion files
    let files = find_companion_files(db_path)?;
    let mut checksums = BTreeMap::new();
    let mut total_bytes = 0u64;

    for src in &files {
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        let dest = snapshot_dir.join(&name);

        // Copy file
        fs::copy(src, &dest)?;

        // Compute checksum
        let hash = sha256(&mut fs::File::open(&dest)?)?;
        let size = fs::metadata(&dest)?.len();
        total_bytes += size;
        checksums.insert(name, hash);
    }

    // Also copy any FTS directory
    let fts_dir = crate::companion_path(db_path, ".fts");
    if fts_dir.is_dir() {
        let dest_fts = snapshot_dir.join("fts");
        copy_dir_recursive(&fts_dir, &dest_fts)?;
        let size = dir_size(&dest_fts);
        total_bytes += size;
        checksums.insert("fts/".to_string(), format!("dir:{size}bytes"));
    }

    let meta = SnapshotMeta {
        id,
        created_at: now,
        label: label.to_string(),
        total_bytes,
        file_count: checksums.len(),
        checksums,
    };

    // Write metadata
    let meta_path = snapshot_dir.join("snapshot.json");
    let meta_json =
        serde_json::to_string_pretty(&meta).map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    fs::write(&meta_path, meta_json)?;

    Ok(meta)
}

/// List all snapshots for a database.
#[deprecated(
    note = "unwired and redundant with the branch API (`axil branch list` / \
            `crate::branch_list`); use that instead. Slated for removal."
)]
pub fn list_snapshots(db_path: &Path) -> io::Result<Vec<SnapshotMeta>> {
    let snap_dir = snapshots_dir(db_path);
    if !snap_dir.exists() {
        return Ok(Vec::new());
    }

    let mut snapshots = Vec::new();
    for entry in fs::read_dir(&snap_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let meta_path = entry.path().join("snapshot.json");
            if meta_path.exists() {
                if let Ok(content) = fs::read_to_string(&meta_path) {
                    if let Ok(meta) = serde_json::from_str::<SnapshotMeta>(&content) {
                        snapshots.push(meta);
                    }
                }
            }
        }
    }

    snapshots.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(snapshots)
}

/// Restore a snapshot by copying files back to the database location.
///
/// Before anything is touched, every file the snapshot lists must be there and
/// match its checksum (the full-text index has none and only has to be there);
/// a damaged snapshot is refused with [`io::ErrorKind::InvalidData`]. If a
/// write fails later (a full disk, say), the database is left incomplete; the
/// snapshot is not changed, so restoring can be tried again.
///
/// The files are written over in place, so no process may have the database
/// open meanwhile (a warm `axil daemon`, say): it would go on with its own
/// view of the files and write it back over the copy. If another handle holds
/// the database file, `.vec`, `.graph` or `.ts` locked, the restore is refused
/// with [`io::ErrorKind::ResourceBusy`], again before anything is touched;
/// those that exist are then held locked until all is restored. The full-text
/// index is a directory without such a lock. One that is open by itself, not
/// through its database, is only noticed on Windows, which refuses to move it.
#[deprecated(note = "unwired and redundant with the branch API; use that instead. \
            Slated for removal in a future major version.")]
pub fn restore_snapshot(db_path: &Path, snapshot_id: &str) -> io::Result<SnapshotMeta> {
    restore_snapshot_with(db_path, snapshot_id, || {})
}

/// [`restore_snapshot`], calling `before_unlock` when all is restored and the
/// files are still locked.
fn restore_snapshot_with(
    db_path: &Path,
    snapshot_id: &str,
    before_unlock: impl FnOnce(),
) -> io::Result<SnapshotMeta> {
    let snap_dir = snapshots_dir(db_path).join(snapshot_id);
    if !snap_dir.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("snapshot not found: {snapshot_id}"),
        ));
    }

    let meta_path = snap_dir.join("snapshot.json");
    let meta_content = fs::read_to_string(&meta_path)?;
    let meta: SnapshotMeta = serde_json::from_str(&meta_content)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let damaged = |what: String| {
        let message = format!("snapshot {snapshot_id} is damaged: {what}");
        io::Error::new(io::ErrorKind::InvalidData, message)
    };
    for (name, expected_hash) in &meta.checksums {
        // Joined without its `/`: a `\\?\` path on Windows takes it literally.
        let dir_name = name.strip_suffix('/');
        let src = snap_dir.join(dir_name.unwrap_or(name));
        let found = match fs::metadata(&src) {
            Ok(found) => found.is_dir() == dir_name.is_some(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        if !found {
            return Err(damaged(format!("{name} is missing")));
        }
        if dir_name.is_none() {
            let actual_hash = sha256(&mut fs::File::open(&src)?)?;
            if actual_hash != *expected_hash {
                return Err(damaged(format!(
                    "checksum mismatch for {name}: expected {expected_hash}, got {actual_hash}"
                )));
            }
        }
    }

    // The snapshot's copy of a live file and its checksum. The name may be
    // recorded in another case than the path given now, where file names
    // ignore case.
    let copy_of = |live: &Path| {
        let name = live.file_name()?.to_str()?.to_lowercase();
        let mut listed = meta.checksums.iter();
        let (recorded, hash) = listed.find(|(listed, _)| listed.to_lowercase() == name)?;
        Some((snap_dir.join(recorded), hash.as_str()))
    };
    let (main_copy, main_hash) = copy_of(db_path)
        .ok_or_else(|| damaged(format!("it does not list {}", db_path.display())))?;

    // A process that may hold it is asked to let go first (see
    // `crate::open_guard`); redb locks the file while a handle has it open.
    crate::open_guard(db_path);
    let mut held = lock_existing(db_path)?;
    let mut companions = Vec::new();
    for suffix in COMPANION_SUFFIXES {
        let live = crate::companion_path(db_path, suffix);
        let held = lock_existing(&live)?;
        companions.push((live, held));
    }
    // Moved in one step before any file is written: if Windows refuses, because
    // a file in it is open, nothing has changed. The full-text engine uses the
    // same name for an index it replaces, and clears it away too.
    let live_fts = crate::companion_path(db_path, ".fts");
    let replaced_fts = crate::companion_path(db_path, ".fts.old");
    ignore_not_found(fs::remove_dir_all(&replaced_fts))?;
    ignore_not_found(fs::rename(&live_fts, &replaced_fts))?;

    overwrite(&main_copy, main_hash, db_path, held.as_mut())?;
    for (live, held) in &mut companions {
        match copy_of(live) {
            Some((copy, hash)) => overwrite(&copy, hash, live, held.as_mut())?,
            // It describes records of the database that was replaced.
            None => {
                drop(held.take());
                ignore_not_found(fs::remove_file(live))?;
            }
        }
    }
    if meta.checksums.contains_key("fts/") {
        copy_dir_recursive(&snap_dir.join("fts"), &live_fts)?;
    }
    before_unlock();
    // Everything is restored: a leftover of the old index is only garbage, and
    // the next restore or rebuild tries again to remove it.
    let _ = fs::remove_dir_all(&replaced_fts);

    Ok(meta)
}

// ── Helpers ─────────────────────────────────────────────────────────

/// The companions a snapshot covers that are single files; `.fts` is a
/// directory.
const COMPANION_SUFFIXES: [&str; 3] = [".vec", ".graph", ".ts"];

/// Open `path` for writing and lock it, `None` if there is no such file.
fn lock_existing(path: &Path) -> io::Result<Option<fs::File>> {
    let file = match fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!(
                "{} is open in another process, such as a running `axil daemon`: \
                 stop it before restoring",
                path.display()
            ),
        )),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Make `dest` a copy of `src`, whose checksum is `hash`, through the handle
/// that holds `dest` locked if it exists. On Windows a lock keeps out every
/// other handle, this process's too: `fs::copy` over a locked file fails, and
/// deletes it.
fn overwrite(src: &Path, hash: &str, dest: &Path, held: Option<&mut fs::File>) -> io::Result<()> {
    let Some(held) = held else {
        return fs::copy(src, dest).map(drop);
    };
    // One that is the same already may be a hard link to `src`, which Windows
    // then can't read: it is the file that is locked.
    if held.metadata()?.len() == fs::metadata(src)?.len() && sha256(held)? == hash {
        return Ok(());
    }
    held.rewind()?;
    let len = io::copy(&mut fs::File::open(src)?, held)?;
    held.set_len(len)
}

fn ignore_not_found(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn snapshots_dir(db_path: &Path) -> PathBuf {
    let mut p = db_path.as_os_str().to_owned();
    p.push(".snapshots");
    PathBuf::from(p)
}

fn find_companion_files(db_path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();

    // Main database file
    if db_path.exists() {
        files.push(db_path.to_path_buf());
    }

    for suffix in COMPANION_SUFFIXES {
        let companion = crate::companion_path(db_path, suffix);
        if companion.exists() {
            files.push(companion);
        }
    }

    Ok(files)
}

fn sha256(file: &mut fs::File) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn dir_size(path: &Path) -> u64 {
    let mut size = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    size += meta.len();
                } else if meta.is_dir() {
                    size += dir_size(&entry.path());
                }
            }
        }
    }
    size
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let dest_path = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &dest_path)?;
        } else {
            fs::copy(entry.path(), &dest_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // These tests exercise the deprecated snapshot helpers on purpose — keep
    // them covered until the functions are removed in a future major version.
    #![allow(deprecated)]
    use super::*;

    #[test]
    fn create_and_list_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        fs::write(&db_path, b"test database content").unwrap();

        let meta = create_snapshot(&db_path, "test snapshot").unwrap();
        assert_eq!(meta.label, "test snapshot");
        assert!(meta.total_bytes > 0);
        assert!(meta.file_count > 0);

        let snapshots = list_snapshots(&db_path).unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].id, meta.id);
    }

    #[test]
    fn restore_snapshot_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        let original_content = b"original database content";
        fs::write(&db_path, original_content).unwrap();

        let meta = create_snapshot(&db_path, "before change").unwrap();

        // Modify the database
        fs::write(&db_path, b"modified content").unwrap();
        assert_ne!(fs::read(&db_path).unwrap(), original_content);

        // Restore
        restore_snapshot(&db_path, &meta.id).unwrap();
        assert_eq!(fs::read(&db_path).unwrap(), original_content);
    }

    /// Every file a snapshot covers, each holding `content` and its own name.
    fn write_all_files(db_path: &Path, content: &str) {
        fs::write(db_path, format!("{content} main")).unwrap();
        for suffix in COMPANION_SUFFIXES {
            let path = crate::companion_path(db_path, suffix);
            fs::write(path, format!("{content} {suffix}")).unwrap();
        }
        let fts = crate::companion_path(db_path, ".fts");
        fs::create_dir_all(&fts).unwrap();
        fs::write(fts.join("segment"), format!("{content} segment")).unwrap();
    }

    /// Every file next to the database except the snapshots, with its content.
    fn read_all_files(db_path: &Path) -> BTreeMap<String, String> {
        fn read_dir(dir: &Path, prefix: &str, files: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = format!("{prefix}{}", path.file_name().unwrap().to_str().unwrap());
                if name.ends_with(".snapshots") {
                    continue;
                }
                if path.is_dir() {
                    read_dir(&path, &format!("{name}/"), files);
                    files.insert(format!("{name}/"), String::new());
                } else {
                    files.insert(name, fs::read_to_string(&path).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        read_dir(db_path.parent().unwrap(), "", &mut files);
        files
    }

    #[test]
    fn restoring_a_database_held_open_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        write_all_files(&db_path, "snapshotted");
        let snapshotted = read_all_files(&db_path);
        let meta = create_snapshot(&db_path, "before").unwrap();
        write_all_files(&db_path, "current");
        let current = read_all_files(&db_path);

        // An engine can hold its companion without the database file.
        for suffix in ["", ".vec", ".graph", ".ts"] {
            let holder = fs::File::open(crate::companion_path(&db_path, suffix)).unwrap();
            holder.lock().unwrap();
            let err = restore_snapshot(&db_path, &meta.id).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::ResourceBusy, "{suffix}: {err}");
            // Windows lets no other handle read a locked file.
            drop(holder);
            assert_eq!(read_all_files(&db_path), current, "{suffix}");
        }
        restore_snapshot(&db_path, &meta.id).unwrap();
        assert_eq!(read_all_files(&db_path), snapshotted);
    }

    #[test]
    fn the_database_stays_locked_until_all_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        write_all_files(&db_path, "snapshotted");
        let snapshotted = read_all_files(&db_path);
        let meta = create_snapshot(&db_path, "locked").unwrap();
        write_all_files(&db_path, "current");
        let mut checked = false;
        restore_snapshot_with(&db_path, &meta.id, || {
            for suffix in ["", ".vec", ".graph", ".ts"] {
                let other = fs::File::open(crate::companion_path(&db_path, suffix)).unwrap();
                let lock = other.try_lock();
                assert!(
                    matches!(lock, Err(fs::TryLockError::WouldBlock)),
                    "{suffix}"
                );
            }
            // The last file to be restored; no lock keeps it from being read.
            let segment = crate::companion_path(&db_path, ".fts").join("segment");
            assert_eq!(fs::read(segment).unwrap(), b"snapshotted segment");
            checked = true;
        })
        .unwrap();
        assert!(checked);
        assert_eq!(read_all_files(&db_path), snapshotted);
    }

    #[cfg(windows)]
    #[test]
    fn an_open_full_text_index_stops_a_restore_before_it_starts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        write_all_files(&db_path, "snapshotted");
        let meta = create_snapshot(&db_path, "index open").unwrap();
        write_all_files(&db_path, "current");
        let current = read_all_files(&db_path);

        let segment = crate::companion_path(&db_path, ".fts").join("segment");
        let reader = fs::File::open(segment).unwrap();
        restore_snapshot(&db_path, &meta.id).unwrap_err();
        drop(reader);
        assert_eq!(read_all_files(&db_path), current);
    }

    #[test]
    fn restore_brings_back_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        write_all_files(&db_path, "the snapshotted, longer content");
        let snapshotted = read_all_files(&db_path);
        let meta = create_snapshot(&db_path, "all").unwrap();

        write_all_files(&db_path, "current");
        let newer_segment = crate::companion_path(&db_path, ".fts").join("newer");
        fs::write(&newer_segment, "current").unwrap();
        restore_snapshot(&db_path, &meta.id).unwrap();
        assert_eq!(read_all_files(&db_path), snapshotted);

        // Shorter than what it replaces.
        write_all_files(&db_path, &"current ".repeat(100));
        restore_snapshot(&db_path, &meta.id).unwrap();
        assert_eq!(read_all_files(&db_path), snapshotted);

        // The files are gone.
        for name in snapshotted.keys().filter(|name| !name.contains('/')) {
            fs::remove_file(dir.path().join(name)).unwrap();
        }
        fs::remove_dir_all(crate::companion_path(&db_path, ".fts")).unwrap();
        restore_snapshot(&db_path, &meta.id).unwrap();
        assert_eq!(read_all_files(&db_path), snapshotted);
    }

    /// `canonicalize` gives a `\\?\` path on Windows, where file names also
    /// ignore case.
    #[test]
    fn a_snapshot_is_restored_under_another_spelling_of_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        write_all_files(&db_path, "snapshotted");
        let snapshotted = read_all_files(&db_path);
        let meta = create_snapshot(&db_path, "spelling").unwrap();

        let mut spellings = vec![db_path.canonicalize().unwrap()];
        if cfg!(windows) {
            spellings.push(dir.path().join("TEST.axil"));
        }
        for spelling in spellings {
            write_all_files(&db_path, "current");
            restore_snapshot(&spelling, &meta.id).unwrap();
            // A directory made again has the spelling given now.
            let restored = read_all_files(&db_path).into_iter();
            let restored: BTreeMap<_, _> = restored
                .map(|(name, text)| (name.to_lowercase(), text))
                .collect();
            assert_eq!(restored, snapshotted, "{spelling:?}");
        }
    }

    /// Tools that save space by hard-linking equal files make the snapshot and
    /// the live database one file.
    #[test]
    fn a_snapshot_hard_linked_to_the_database_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        write_all_files(&db_path, "snapshotted");
        let snapshotted = read_all_files(&db_path);
        let meta = create_snapshot(&db_path, "linked").unwrap();
        write_all_files(&db_path, "current");
        let snap_dir = snapshots_dir(&db_path).join(&meta.id);
        for name in ["test.axil", "test.axil.graph"] {
            let live = dir.path().join(name);
            fs::remove_file(&live).unwrap();
            fs::hard_link(snap_dir.join(name), &live).unwrap();
        }

        for _ in 0..2 {
            restore_snapshot(&db_path, &meta.id).unwrap();
            assert_eq!(read_all_files(&db_path), snapshotted);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_private_database_is_private_when_restored_after_it_is_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        fs::write(&db_path, "snapshotted").unwrap();
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600)).unwrap();
        let meta = create_snapshot(&db_path, "private").unwrap();
        fs::remove_file(&db_path).unwrap();
        restore_snapshot(&db_path, &meta.id).unwrap();
        let mode = fs::metadata(&db_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn restore_removes_companions_the_snapshot_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        fs::write(&db_path, "snapshotted").unwrap();
        let snapshotted = read_all_files(&db_path);
        let meta = create_snapshot(&db_path, "core only").unwrap();

        write_all_files(&db_path, "current");
        restore_snapshot(&db_path, &meta.id).unwrap();
        assert_eq!(read_all_files(&db_path), snapshotted);
    }

    #[test]
    fn a_damaged_snapshot_leaves_the_database_alone() {
        type Damage = fn(&Path);
        let damages: [(&str, Damage); 5] = [
            ("no database file", |s| {
                fs::remove_file(s.join("test.axil")).unwrap()
            }),
            ("no graph", |s| {
                fs::remove_file(s.join("test.axil.graph")).unwrap()
            }),
            ("no full-text index", |s| {
                fs::remove_dir_all(s.join("fts")).unwrap()
            }),
            ("changed vectors", |s| {
                fs::write(s.join("test.axil.vec"), "changed").unwrap()
            }),
            ("a database file it never listed", |s| {
                let path = s.join("snapshot.json");
                let mut meta: SnapshotMeta =
                    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                meta.checksums.remove("test.axil").unwrap();
                fs::write(&path, serde_json::to_string(&meta).unwrap()).unwrap();
            }),
        ];
        for (what, damage) in damages {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("test.axil");
            write_all_files(&db_path, "snapshotted");
            let meta = create_snapshot(&db_path, "damaged").unwrap();
            write_all_files(&db_path, "current");
            let current = read_all_files(&db_path);

            damage(&snapshots_dir(&db_path).join(&meta.id));
            let err = restore_snapshot(&db_path, &meta.id).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{what}: {err}");
            assert_eq!(read_all_files(&db_path), current, "{what}");
        }
    }

    #[test]
    fn a_real_database_is_restored_once_it_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.axil");
        let db = crate::Axil::open(&db_path).build().unwrap();
        db.insert("notes", serde_json::json!({"n": 1})).unwrap();
        drop(db);
        let meta = create_snapshot(&db_path, "one note").unwrap();

        let db = crate::Axil::open(&db_path).build().unwrap();
        db.insert("notes", serde_json::json!({"n": 2})).unwrap();
        let err = restore_snapshot(&db_path, &meta.id).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ResourceBusy, "{err}");
        assert_eq!(db.list("notes").unwrap().len(), 2);
        drop(db);

        restore_snapshot(&db_path, &meta.id).unwrap();
        let db = crate::Axil::open(&db_path).build().unwrap();
        assert_eq!(db.list("notes").unwrap().len(), 1);
    }

    #[test]
    fn empty_snapshots_list() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("nonexistent.axil");
        let snapshots = list_snapshots(&db_path).unwrap();
        assert!(snapshots.is_empty());
    }
}
