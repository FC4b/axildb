//! The full-text index's writer lock, through the `axil` binary: a command
//! that finds it held treats the database as busy, as it does for every
//! other store. A write waits for it, a read falls back to core only, and a
//! command that does neither says the database is busy, which is what the
//! hook drainer looks for before it queues a job again.
#![cfg(feature = "fts")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use axil_core::Axil;
use axil_fts::{AxilBuilderFtsExt, FtsEngine};
use serde_json::json;

/// A database holding one record and a full-text index, in a directory that
/// also stands in for the home, so the user's own config stays out of it.
struct Project {
    dir: tempfile::TempDir,
    record_id: String,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("memory.axil"))
            .with_fts_engine()
            .unwrap()
            .build()
            .unwrap();
        let record = db
            .insert("notes", json!({"summary": "already there"}))
            .unwrap();
        Self {
            record_id: record.id.to_string(),
            dir,
        }
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("memory.axil")
    }

    /// Take the writer lock and nothing else, as a process that is closing
    /// the database, or one that holds only the index, would.
    fn hold_writer(&self) -> FtsEngine {
        FtsEngine::open(&self.db()).unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let home: &Path = self.dir.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_axil"));
        cmd.current_dir(home)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("AXIL_DAEMON", "off")
            .env_remove("AXIL_DB")
            .env_remove("CLAUDE_PROJECT_DIR")
            .arg("--db")
            .arg(self.db())
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
}

#[test]
fn store_waits_for_a_held_full_text_writer() {
    let project = Project::new();
    let held = project.hold_writer();

    let mut store = project
        .command(&["store", "notes", r#"{"summary":"waited for"}"#])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let early = store.try_wait().unwrap();
    drop(held);
    let out = store.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        early.is_none(),
        "store gave up while the lock was held: {stderr}"
    );
    assert!(out.status.success(), "store failed: {stderr}");

    let listed = project.command(&["list", "notes"]).output().unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("waited for"));
}

#[test]
fn a_command_that_does_not_wait_says_the_database_is_busy() {
    let project = Project::new();
    let _held = project.hold_writer();

    let out = project
        .command(&["delete", &project.record_id])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "delete ran with the writer held");
    assert!(stderr.contains("database busy"), "stderr: {stderr}");
}

#[test]
fn list_reads_past_a_held_full_text_writer() {
    let project = Project::new();
    let _held = project.hold_writer();

    let out = project.command(&["list", "notes"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "list failed: {stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("already there"));
}
