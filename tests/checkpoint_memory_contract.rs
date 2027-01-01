//! Contract test between modules — `checkpoint` and `memory` must
//! agree on the `_sessions` table name, the `status="active"`
//! sentinel, and the minimal row shape.
//!
//! `checkpoint` deliberately stays a leaf module (no dep on
//! `memory`) so it hard-codes those strings. This test catches
//! the silent-drift bug where memory renames either side and checkpoint
//! quietly stops finding sessions.
//!
//! Strategy: write a session through `memory`'s public API,
//! then assert `checkpoint` reuses it instead of inserting a new
//! one. If the table name or status sentinel ever drift apart,
//! `ensure_active_session` inserts a *second* row and the assertion
//! fails — pointing the maintainer at the contract before users hit
//! it.

#![cfg(all(feature = "checkpoint", feature = "memory"))]

use axildb::Axil;
use axildb::checkpoint::{snapshot, Checkpoint};
use axildb::memory::{types::TABLE_SESSIONS, WorkingMemory};
use serde_json::json;

fn temp_db() -> (Axil, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let db = Axil::open(&path).build().unwrap();
    (db, dir)
}

#[test]
fn checkpoint_reuses_session_started_by_memory() {
    let (db, _dir) = temp_db();

    // Memory writes a session through its public lifecycle API.
    let wm = WorkingMemory::new(&db);
    let session = wm
        .start_session(Some(json!({"task": "contract test"})))
        .expect("start_session");

    // Checkpoint sees the row and attaches to it.
    let checkpoint = Checkpoint::from_value(json!({"goal": "cross-crate"})).unwrap();
    let record = snapshot(&db, &checkpoint).expect("snapshot");

    assert_eq!(
        record.data["session_id"].as_str().unwrap(),
        session.id.to_string(),
        "checkpoint must reuse memory's active session — string drift in \
         table name or status sentinel will surface here",
    );
    // Sanity: exactly one session row exists. If checkpoint inserted a
    // second one because it disagreed on the table name, this fails.
    let sessions = db.list(TABLE_SESSIONS).unwrap();
    assert_eq!(
        sessions.len(),
        1,
        "expected exactly the memory-started session; got {} rows",
        sessions.len(),
    );
}

#[test]
fn checkpoint_creates_session_with_shape_memory_recognizes() {
    let (db, _dir) = temp_db();

    // Checkpoint with no prior session — it auto-creates one.
    let checkpoint = Checkpoint::from_value(json!({"goal": "auto-create"})).unwrap();
    let _ = snapshot(&db, &checkpoint).expect("snapshot");

    // Memory's session lister must see the auto-created row through
    // its own filter (status="active"). If checkpoint's row shape drifts
    // from what memory's lister expects, this returns zero.
    let wm = WorkingMemory::new(&db);
    let active = wm
        .list_sessions(true)
        .expect("list active sessions");
    assert_eq!(
        active.len(),
        1,
        "memory's list_sessions(active_only=true) must see checkpoint's \
         auto-created row — drift in the status sentinel will surface here",
    );
}

/// In a database with vectors, a checkpoint without a summary gets one made from
/// its goal and next steps, for recall to find it. The resume block shows those
/// anyway. A summary that the agent wrote says something of its own.
#[cfg(feature = "vector")]
#[test]
fn the_resume_block_says_everything_once() {
    use axildb::checkpoint::{current_checkpoint, render_resume_block};
    use axildb::vector::AxilBuilderVectorExt;
    let dir = tempfile::tempdir().unwrap();
    let db = Axil::open(dir.path().join("test.axil"));
    let db = db.with_vector(4).unwrap().build().unwrap();
    let block = |fields: serde_json::Value| {
        snapshot(&db, &Checkpoint::from_value(fields).unwrap()).unwrap();
        let (stored, _) = current_checkpoint(&db).unwrap();
        assert!(stored.summary.is_some(), "{stored:?}");
        render_resume_block(&db, &stored).unwrap()
    };
    let text = block(json!({"goal": "ship it", "next_steps": ["test it"]}));
    assert_eq!(text.matches("ship it").count(), 1, "{text}");
    let text = block(json!({"goal": "ship it", "summary": "half done"}));
    assert!(text.contains("- half done\n"), "{text}");
    let text = block(json!({"summary": "only this"}));
    assert!(text.contains("- only this\n"), "{text}");
}
