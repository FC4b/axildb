//! What an ingested SCIP index lets `recall-for-entity` and `recall-for-file`
//! find, through the `axil` binary: the memories about code this code really
//! uses, and not those about code that only happens to use `String` too.
#![cfg(feature = "scip")]

use std::path::{Path, PathBuf};
use std::process::Command;

use axil_core::{Axil, RecordId};
use axil_graph::AxilBuilderGraphExt;
use axil_scip::proto::{self, symbol_role};
use prost::Message;
use serde_json::{json, Value};

const HANDLE: &str = "rust-analyzer cargo app 0.1.0 api/handle().";
const LOGIN: &str = "rust-analyzer cargo app 0.1.0 auth/login().";
const CONFIG: &str = "rust-analyzer cargo app 0.1.0 config/Config#";
const EXPORT: &str = "rust-analyzer cargo app 0.1.0 report/export().";
const STRING: &str =
    "rust-analyzer cargo alloc https://github.com/rust-lang/rust/library/alloc string/String#";

/// `api::handle` calls `login` and takes a `Config`. `report::export` has
/// nothing to do with it, but both name `String` and have a first variable.
struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        Axil::open(project.db())
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap();
        let index = proto::Index {
            documents: vec![
                doc("src/api.rs", HANDLE, &[LOGIN, CONFIG, STRING, "local 1"]),
                doc("src/auth.rs", LOGIN, &[]),
                doc("src/config.rs", CONFIG, &[]),
                doc("src/report.rs", EXPORT, &[STRING, "local 1"]),
            ],
            ..Default::default()
        };
        let scip = project.dir.path().join("index.scip");
        std::fs::write(&scip, index.encode_to_vec()).unwrap();
        project.axil(&["ingest-scip", scip.to_str().unwrap()]);
        project
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("memory.axil")
    }

    /// Store a decision that mentions the entity of each symbol that has one.
    fn remember(&self, summary: &str, symbols: &[&str]) {
        let db = Axil::open(self.db())
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap();
        let record = db
            .insert("decisions", json!({ "summary": summary }))
            .unwrap();
        for entity in db.list("_entities").unwrap() {
            if symbols.iter().any(|s| entity.data["canonical_id"] == **s) {
                mention(&db, &record.id, &entity.id);
            }
        }
    }

    fn axil(&self, args: &[&str]) -> Value {
        let home: &Path = self.dir.path();
        let out = Command::new(env!("CARGO_BIN_EXE_axil"))
            .current_dir(home)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("AXIL_DAEMON", "off")
            .env_remove("AXIL_DB")
            .env_remove("CLAUDE_PROJECT_DIR")
            .arg("--db")
            .arg(self.db())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "axil {args:?}: {out:?}");
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("axil {args:?} printed no JSON ({e}): {out:?}"))
    }

    /// The summaries a recall command returns, sorted.
    fn recalled(&self, args: &[&str]) -> Vec<String> {
        let out = self.axil(args);
        let mut found: Vec<String> = out["results"]
            .as_array()
            .unwrap_or_else(|| panic!("no results array: {out}"))
            .iter()
            .map(|r| r["summary"].as_str().unwrap().to_string())
            .collect();
        found.sort();
        found
    }
}

fn mention(db: &Axil, record: &RecordId, entity: &RecordId) {
    db.relate(record, "mentions", entity, None).unwrap();
}

/// A file that defines `symbol`, with a body that names each of `uses`.
fn doc(path: &str, symbol: &str, uses: &[&str]) -> proto::Document {
    let definition = |symbol: &str, line: i32, end: i32| proto::Occurrence {
        range: vec![line, 4, 10],
        symbol: symbol.into(),
        symbol_roles: symbol_role::DEFINITION,
        enclosing_range: vec![line, 0, end, 0],
        ..Default::default()
    };
    let mut occurrences = vec![definition(symbol, 1, 50)];
    for (line, used) in (10..).zip(uses) {
        if used.starts_with("local ") {
            occurrences.push(definition(used, line, line));
        }
        occurrences.push(proto::Occurrence {
            range: vec![line, 20, 30],
            symbol: (*used).into(),
            symbol_roles: symbol_role::READ_ACCESS,
            ..Default::default()
        });
    }
    proto::Document {
        language: "Rust".into(),
        relative_path: path.into(),
        occurrences,
        ..Default::default()
    }
}

#[test]
fn recall_follows_what_the_code_uses_and_not_what_everything_uses() {
    let project = Project::new();
    project.remember("tokens expire after an hour", &[LOGIN]);
    project.remember("read the port once at startup", &[CONFIG]);
    project.remember("write rows in batches", &[EXPORT]);
    // What an agent stores about a type everybody uses, or an older ingest's
    // local variable, says nothing about this function.
    project.remember("prefer borrowed text", &[STRING, "local 1"]);

    let used = [
        "read the port once at startup",
        "tokens expire after an hour",
    ];
    assert_eq!(
        project.recalled(&["recall-for-entity", HANDLE, "--depth", "3"]),
        used
    );
    assert_eq!(project.recalled(&["recall-for-file", "src/api.rs"]), used);
    // And the other way: nothing leads from the export to the handler.
    assert_eq!(
        project.recalled(&["recall-for-file", "src/report.rs"]),
        ["write rows in batches"]
    );
    // What uses the type: a reference is followed back to the code it is in.
    assert_eq!(
        project.recalled(&["recall-for-entity", CONFIG, "--depth", "2"]),
        used
    );
}
