//! `axil maintain --in-background`, as every session start runs it: the
//! process it leaves behind opens the same database and does the work. (That
//! nobody waits for such a process is tested where it is started, in
//! `src/detach.rs`.)
//!
//! On Windows it did neither: Git's `sh` changed the database's path on the
//! way, so each run ended at once with "syntax is incorrect (os error 123)".

#![cfg(feature = "cli")]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn axil(db: &Path, args: &[&str]) -> String {
    axil_in(Path::new("."), db, args)
}

fn axil_in(dir: &Path, db: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_axil"))
        .current_dir(dir)
        .arg("--db")
        .arg(db)
        .args(args)
        .env_remove("AXIL_DB")
        // One process per command: another test's daemon has no part in this.
        .env("AXIL_DAEMON", "off")
        .stdin(Stdio::null())
        .output()
        .expect("run axil");
    assert!(
        out.status.success(),
        "axil {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn the_process_left_behind_does_the_work_and_leaves_no_lock() {
    let dir = tempfile::tempdir().unwrap();
    // A space and a quote, for whatever builds a command line from the path.
    let home = dir.path().join("it's a project").join(".axil");
    let db = home.join("memory.axil");
    does_the_work(&home, &db);
}

/// `axil --db memory.axil`: a path that names no directory.
#[test]
fn a_database_named_without_a_directory_works_too() {
    let dir = tempfile::tempdir().unwrap();
    does_the_work(dir.path(), Path::new("memory.axil"));
}

fn does_the_work(home: &Path, db: &Path) {
    std::fs::create_dir_all(home).unwrap();
    let axil = |db: &Path, args: &[&str]| axil_in(home, db, args);
    axil(db, &["init"]);
    let note = r#"{"summary":"the connection pool holds 32 connections"}"#;
    axil(db, &["store", "decisions", note]);

    let out = axil(db, &["maintain", "--if-stale", "--in-background"]);
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["spawned"], true, "{out}");

    let lock = home.join("maintain.lock");
    let start = Instant::now();
    while lock.exists() && start.elapsed() < Duration::from_secs(120) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let log = std::fs::read_to_string(home.join("maintain.log")).unwrap();
    assert!(!lock.exists(), "the lock was left behind: {log}");
    assert!(!log.contains("error"), "{log}");
    let runs = axil(db, &["list", "_maintenance_runs"]);
    let safe_ones = [
        ("snapshot", true),
        ("health_report", true),
        ("recall_vectors", true),
        ("name_links", cfg!(feature = "scip")),
        ("graph_file", cfg!(feature = "graph")),
    ];
    for (task, _) in safe_ones.iter().filter(|(_, is_built_in)| *is_built_in) {
        assert!(runs.contains(&format!("\"{task}\"")), "{task}: {runs}");
    }
}

#[test]
fn a_run_removes_the_lock_it_holds_even_if_it_fails_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("memory.axil");
    let lock = dir.path().join("maintain.lock");
    std::fs::write(&lock, "1").unwrap();
    // Someone runs it by hand while the background run is at work.
    axil(&db, &["init"]);
    axil(&db, &["maintain", "--dry-run"]);
    axil(&db, &["maintain"]);
    assert!(lock.exists());

    // Switched off after the background run was started.
    let config = dir.path().join("axil.toml");
    std::fs::write(&config, "[maintenance]\nauto = false\n").unwrap();
    let out = axil(&db, &["maintain", "--if-stale", "--holds-lock"]);
    assert!(out.contains("disabled"), "{out}");
    assert!(!lock.exists());

    std::fs::write(&lock, "1").unwrap();
    std::fs::write(&db, "not a database").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_axil"))
        .arg("--db")
        .arg(&db)
        .args(["maintain", "--holds-lock"])
        .env("AXIL_DAEMON", "off")
        .output()
        .expect("run axil");
    assert!(!out.status.success());
    assert!(!lock.exists());
}
