//! Indexing a project again leaves each file its row, because the code graph's
//! edges end there.

#![cfg(all(feature = "graph", feature = "indexer"))]

use std::path::Path;

use axildb::{Axil, Direction, Record, RecordId};
use axildb::graph::AxilBuilderGraphExt;
use axildb::indexer::freshness::check_freshness;
use axildb::indexer::{IndexConfig, ProjectIndexer};
use serde_json::json;

struct Project {
    db: Axil,
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join(".axil.db"))
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap();
        let project = Project { db, dir };
        project.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        );
        project.write("src/lib.rs", "pub fn login() {}\n");
        project.write("src/user.rs", "pub fn greet() {}\n");
        project
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn index(&self, full: bool) {
        let indexer = ProjectIndexer::new(&self.db, IndexConfig::default());
        let root: &Path = self.dir.path();
        match full {
            true => indexer.index_full(root).unwrap(),
            false => indexer.index_incremental(root).unwrap(),
        };
    }

    fn rows(&self, path: &str) -> Vec<Record> {
        let mut rows = self.db.list("_idx_files").unwrap();
        rows.retain(|row| row.data["path"] == path);
        rows
    }

    fn row(&self, path: &str) -> Record {
        let [row] = self.rows(path).try_into().unwrap();
        row
    }

    /// A symbol of the code graph that is defined in the file with this row.
    fn define(&self, name: &str, file: &RecordId) -> RecordId {
        let entity = json!({"name": name, "canonical_id": name, "source_text": "scip"});
        let entity = self.db.insert("_entities", entity).unwrap().id;
        self.db.relate(&entity, "defined_in", file, None).unwrap();
        entity
    }

    fn is_defined_in(&self, symbol: &RecordId) -> Vec<RecordId> {
        let edges = self.db.edges(symbol, Some("defined_in"), Direction::Out);
        edges.unwrap().into_iter().map(|e| e.to).collect()
    }
}

#[test]
fn a_file_keeps_its_row_and_edges_when_it_changes() {
    for full in [false, true] {
        let project = Project::new();
        project.index(true);
        let before = project.row("src/lib.rs");
        let login = project.define("login", &before.id);
        let gone = project.define("greet", &project.row("src/user.rs").id);

        project.write("src/lib.rs", "pub fn login() {}\npub fn logout() {}\n");
        std::fs::remove_file(project.dir.path().join("src/user.rs")).unwrap();
        project.index(full);

        let after = project.row("src/lib.rs");
        assert_eq!(after.id, before.id, "full: {full}");
        assert_eq!(after.data["line_count"], 2);
        assert_ne!(after.data["content_hash"], before.data["content_hash"]);
        assert_eq!(project.is_defined_in(&login), [after.id.clone()]);
        // One module holds it, as in a new index.
        let contains = project.db.edges(&after.id, Some("contains"), Direction::In);
        assert_eq!(contains.unwrap().len(), 1);
        assert!(project.rows("src/user.rs").is_empty());
        assert!(project.is_defined_in(&gone).is_empty());
    }
}

#[test]
fn a_file_the_code_graph_knew_first_is_taken_over() {
    for full in [false, true] {
        let project = Project::new();
        project.index(true);
        let stub = |path: &str| {
            let stub = json!({"path": path, "summary": "", "_scip_stub": true});
            project.db.insert("_idx_files", stub).unwrap().id
        };
        project.write("src/new.rs", "pub fn fresh() {}\n");
        let new = stub("src/new.rs");
        // The indexer leaves this directory out.
        let generated = stub("target/generated.rs");
        let symbols = [&new, &generated].map(|file| project.define("symbol", file));
        project.index(full);

        let row = project.row("src/new.rs");
        assert_eq!(row.id, new, "full: {full}");
        assert_eq!(row.data.get("_scip_stub"), None);
        assert!(row.data["content_hash"].is_string());
        assert_eq!(project.row("target/generated.rs").id, generated);
        assert_eq!(project.is_defined_in(&symbols[0]), [new]);
        assert_eq!(project.is_defined_in(&symbols[1]), [generated]);
        // Only what the indexer has seen counts as a file of the project.
        let overview = &project.db.list("_idx_project").unwrap()[0];
        assert_eq!(overview.data["file_count"], 4, "{}", overview.data);
        let config = IndexConfig::default();
        let freshness = check_freshness(&project.db, project.dir.path(), &config);
        assert_eq!((freshness.indexed_files, freshness.disk_files), (4, 4));
    }
}

/// The log is for what users do, and has room for 10,000 entries.
#[test]
fn indexing_again_stays_out_of_the_audit_log() {
    let project = Project::new();
    project.db.set_audit_enabled(true);
    project.index(true);
    std::fs::remove_file(project.dir.path().join("src/user.rs")).unwrap();
    project.index(false);
    project.index(true);
    assert!(project.rows("src/user.rs").is_empty());
    assert_eq!(project.db.audit_log(None, None, None, None).len(), 0);
}

#[test]
fn a_second_row_for_a_file_is_removed() {
    for full in [false, true] {
        let project = Project::new();
        project.index(true);
        let first = project.row("src/lib.rs");
        let second = project.db.insert("_idx_files", first.data.clone()).unwrap();
        project.index(full);
        assert_eq!(project.row("src/lib.rs").id, first.id, "full: {full}");
        assert!(project.db.get(&second.id).unwrap().is_none());
    }
}
