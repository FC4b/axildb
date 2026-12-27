//! The open guard and the vector store. A process sets its guard once, so this
//! test has a program of its own.

#![cfg(feature = "vector")]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use axildb::vector::{probe_vector_store, read_stored_dimensions, VectorEngine};

static SEEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn record(path: &Path) {
    SEEN.lock().unwrap().push(path.to_path_buf());
}

/// The probe reads the store before the database is opened, so it asks the
/// open guard first, whether there is a store to read or not.
#[test]
fn probe_runs_the_open_guard_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("test.axil");
    drop(VectorEngine::open(&db, 4).unwrap());
    assert!(axildb::set_open_guard(record));
    let missing = dir.path().join("none.axil");
    probe_vector_store(&db).unwrap();
    read_stored_dimensions(&missing).unwrap();
    assert_eq!(*SEEN.lock().unwrap(), [db, missing]);
}
