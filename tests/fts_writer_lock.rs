//! The full-text index's writer lock, through the `axil` binary: a command
//! that finds it held treats the database as busy, as it does for every
//! other store. A write waits for it, a read falls back to core only, and a
//! command that does neither says the database is busy, which is what the
//! hook drainer looks for before it queues a job again.

#![cfg(feature = "cli")]
#![cfg(feature = "fts")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use axildb::Axil;
use axildb::fts::{AxilBuilderFtsExt, FtsEngine};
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
    ///
    /// A program that another test is starting has a copy of the lock this one
    /// has just let go of, until it runs, so a busy lock is asked for again.
    fn hold_writer(&self) -> FtsEngine {
        let give_up = Instant::now() + Duration::from_secs(5);
        loop {
            match FtsEngine::open(&self.db()) {
                Err(e) if e.is_busy() && Instant::now() < give_up => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                opened => return opened.unwrap(),
            }
        }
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

/// Boot that can't get the writer opens read-only, and still says where to
/// resume.
#[cfg(feature = "checkpoint")]
#[test]
fn boot_keeps_the_resume_block_past_a_held_full_text_writer() {
    let project = Project::new();
    let wrote = project
        .command(&["checkpoint", r#"{"goal":"resume me"}"#])
        .output()
        .unwrap();
    assert!(wrote.status.success(), "checkpoint: {wrote:?}");
    let _held = project.hold_writer();

    let out = project.command(&["boot"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "boot failed: {stderr}");
    assert!(stderr.contains("opening read-only"), "stderr: {stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("## Resume Here"), "stdout: {stdout}");
    assert!(stdout.contains("resume me"), "stdout: {stdout}");
}

/// A hook's queued write that meets a held writer goes back to the queue,
/// rather than being dropped as failed, and runs once the writer is free.
#[test]
fn a_queued_write_waits_out_a_held_full_text_writer() {
    let project = Project::new();
    let queue = project.dir.path().join("hook-queue");
    std::fs::create_dir_all(&queue).unwrap();
    let job = queue.join("20000101T000000Z-1-0.job");
    let store = json!({
        "op": "axil",
        "db_file": "memory.axil",
        "args": ["store", "notes", r#"{"summary":"queued while held"}"#],
    });
    std::fs::write(&job, store.to_string()).unwrap();
    let drain = || {
        let out = project
            .command(&["hook", "drain"])
            // A debug build then gives a busy step up at once, not after
            // minutes of retries.
            .env("AXIL_DEBUG_BUSY_WAIT_MS", "0")
            .output()
            .unwrap();
        assert!(out.status.success(), "drain: {out:?}");
    };

    let held = project.hold_writer();
    drain();
    assert!(job.exists(), "the job was not queued again");

    drop(held);
    drain();
    assert!(!job.exists(), "the job is still queued");
    let listed = project.command(&["list", "notes"]).output().unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert_eq!(listed.matches("queued while held").count(), 1, "{listed}");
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
