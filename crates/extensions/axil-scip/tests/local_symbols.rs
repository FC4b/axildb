//! SCIP numbers local symbols per document: `local 1` in one file has nothing
//! to do with `local 1` in another. These pin that an ingest keeps them out of
//! the graph, where they would join unrelated files through one shared node.

use axil_core::{Axil, Direction, RecordId};
use axil_graph::AxilBuilderGraphExt;
use axil_scip::proto::{self, symbol_role};
use axil_scip::{ingest_scip, ingest_scip_opts, IngestOptions, IngestReport};
use axil_scip::{EDGE_CALLS, EDGE_DEFINED_IN, EDGE_IMPORTS};
use prost::Message;
use serde_json::{json, Value};

const RUN: &str = "rust-analyzer cargo app 0.1.0 main/run().";
const LOGIN: &str = "rust-analyzer cargo app 0.1.0 auth/login().";
const HELPER: &str = "rust-analyzer cargo app 0.1.0 util/helper().";

fn open_db() -> (Axil, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Axil::open(dir.path().join("t.axil"))
        .with_graph_engine()
        .unwrap()
        .build()
        .unwrap();
    (db, dir)
}

/// A definition whose body spans whole lines `first..last`.
fn def(symbol: &str, first: i32, last: i32) -> proto::Occurrence {
    proto::Occurrence {
        range: vec![first, 4, 10],
        symbol: symbol.into(),
        symbol_roles: symbol_role::DEFINITION,
        enclosing_range: vec![first, 0, last, 0],
        ..Default::default()
    }
}

fn reference(symbol: &str, line: i32) -> proto::Occurrence {
    proto::Occurrence {
        range: vec![line, 8, 14],
        symbol: symbol.into(),
        symbol_roles: symbol_role::READ_ACCESS,
        ..Default::default()
    }
}

fn info(symbol: &str, name: &str) -> proto::SymbolInformation {
    proto::SymbolInformation {
        symbol: symbol.into(),
        display_name: name.into(),
        ..Default::default()
    }
}

fn doc(
    path: &str,
    occurrences: Vec<proto::Occurrence>,
    symbols: Vec<proto::SymbolInformation>,
) -> proto::Document {
    proto::Document {
        language: "Rust".into(),
        relative_path: path.into(),
        occurrences,
        symbols,
        ..Default::default()
    }
}

/// `run` and `login`, in a file each, both with a variable numbered 1.
fn two_files_with_a_local_each() -> Vec<proto::Document> {
    vec![
        doc(
            "src/main.rs",
            vec![
                def(RUN, 1, 20),
                def("local 1", 3, 4),
                reference("local 1", 5),
            ],
            vec![info(RUN, "run"), info("local 1", "config")],
        ),
        doc(
            "src/auth.rs",
            vec![
                def(LOGIN, 1, 20),
                def("local 1", 3, 4),
                reference("local 1", 5),
            ],
            vec![info(LOGIN, "login"), info("local 1", "token")],
        ),
    ]
}

fn write_index(dir: &tempfile::TempDir, documents: Vec<proto::Document>) -> std::path::PathBuf {
    let index = proto::Index {
        documents,
        ..Default::default()
    };
    let path = dir.path().join("index.scip");
    std::fs::write(&path, index.encode_to_vec()).unwrap();
    path
}

fn ingest(db: &Axil, dir: &tempfile::TempDir, documents: Vec<proto::Document>) -> IngestReport {
    ingest_scip(db, &write_index(dir, documents)).unwrap()
}

fn canonical_ids(db: &Axil, table: &str) -> Vec<String> {
    let mut ids: Vec<String> = db
        .list(table)
        .unwrap()
        .iter()
        .filter_map(|r| r.data.get("canonical_id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    ids.sort();
    ids
}

fn entity(db: &Axil, canonical_id: &str) -> RecordId {
    db.list("_entities")
        .unwrap()
        .into_iter()
        .find(|r| r.data.get("canonical_id").and_then(Value::as_str) == Some(canonical_id))
        .unwrap_or_else(|| panic!("no entity {canonical_id}"))
        .id
}

fn neighbors(db: &Axil, id: &RecordId, edge: &str, direction: Direction) -> Vec<RecordId> {
    db.graph_index_ref()
        .unwrap()
        .neighbors(id.clone(), Some(edge), direction)
        .unwrap()
}

#[test]
fn locals_of_two_files_do_not_join_them() {
    let (db, dir) = open_db();
    let report = ingest(&db, &dir, two_files_with_a_local_each());

    assert_eq!(canonical_ids(&db, "_entities"), [LOGIN, RUN]);
    assert!(
        canonical_ids(&db, axil_core::SCIP_ALIAS_TABLE)
            .iter()
            .all(|id| !id.starts_with("local ")),
        "a local variable's name must not become a project-wide alias"
    );
    // Without the shared node, neither function reaches the other.
    for symbol in [RUN, LOGIN] {
        let id = entity(&db, symbol);
        assert!(neighbors(&db, &id, EDGE_CALLS, Direction::Both).is_empty());
        assert_eq!(
            neighbors(&db, &id, EDGE_DEFINED_IN, Direction::Out).len(),
            1
        );
    }
    assert_eq!((report.calls_edges, report.defined_in_edges), (0, 2));
}

#[test]
fn a_call_inside_a_local_is_credited_to_the_function_around_it() {
    let (db, dir) = open_db();
    // fn run() { let retry = || login(); }: the closure's range is the
    // tightest one around the call, but the closure is not in the graph.
    ingest(
        &db,
        &dir,
        vec![
            doc(
                "src/main.rs",
                vec![def(RUN, 1, 20), def("local 1", 3, 6), reference(LOGIN, 4)],
                vec![info(RUN, "run"), info("local 1", "retry")],
            ),
            doc(
                "src/auth.rs",
                vec![def(LOGIN, 1, 5)],
                vec![info(LOGIN, "login")],
            ),
        ],
    );

    let callers = neighbors(&db, &entity(&db, LOGIN), EDGE_CALLS, Direction::In);
    assert_eq!(callers, [entity(&db, RUN)]);
}

#[test]
fn relationships_that_name_a_local_are_left_out() {
    let (db, dir) = open_db();
    let implements = |symbol: &str| proto::Relationship {
        symbol: symbol.into(),
        is_implementation: true,
        ..Default::default()
    };
    let mut from_local = info("local 1", "anonymous");
    from_local.relationships = vec![implements(LOGIN)];
    let mut to_local = info(RUN, "run");
    to_local.relationships = vec![implements("local 2")];
    let report = ingest(
        &db,
        &dir,
        vec![doc(
            "src/main.rs",
            vec![def(RUN, 1, 20)],
            vec![from_local, to_local],
        )],
    );

    assert_eq!(canonical_ids(&db, "_entities"), [RUN]);
    assert_eq!(report.implements_edges, 0);
}

#[test]
fn an_import_of_a_local_does_not_match_another_files_local() {
    let (db, dir) = open_db();
    let import = proto::Occurrence {
        symbol_roles: symbol_role::IMPORT,
        ..reference("local 1", 0)
    };
    let mut documents = two_files_with_a_local_each();
    documents.push(doc("src/lib.rs", vec![import], vec![]));
    let report = ingest(&db, &dir, documents);

    assert_eq!(report.imports_edges, 0);
    let files = db.list("_idx_files").unwrap();
    assert_eq!(files.len(), 3);
    for file in files {
        assert!(neighbors(&db, &file.id, EDGE_IMPORTS, Direction::Both).is_empty());
    }
}

#[test]
fn a_local_does_not_stand_in_for_a_provisional_entity() {
    let provisional = json!({
        "name": "helper",
        "canonical_id": "provisional:abc",
        "entity_type": { "code_symbol": { "lang_hint": "rust" } },
    });
    let local_named_helper = || {
        doc(
            "src/main.rs",
            vec![def(RUN, 1, 20), def("local 1", 3, 4)],
            vec![info(RUN, "run"), info("local 1", "helper")],
        )
    };

    // The only `helper` in the index is a variable: nothing to ground on.
    let (db, dir) = open_db();
    db.insert("_entities", provisional.clone()).unwrap();
    let report = ingest(&db, &dir, vec![local_named_helper()]);
    assert_eq!(report.provisional_upgraded, 0);
    assert_eq!(canonical_ids(&db, "_entities"), ["provisional:abc", RUN]);

    // A variable of the same name doesn't make the function ambiguous.
    let (db, dir) = open_db();
    db.insert("_entities", provisional).unwrap();
    let util = doc(
        "src/util.rs",
        vec![def(HELPER, 1, 5)],
        vec![info(HELPER, "helper")],
    );
    let report = ingest(&db, &dir, vec![local_named_helper(), util]);
    assert_eq!(
        (report.provisional_upgraded, report.provisional_ambiguous),
        (1, 0)
    );
    assert_eq!(canonical_ids(&db, "_entities"), [RUN, HELPER]);
}

#[test]
fn a_dry_run_counts_what_a_real_run_writes() {
    let (db, dir) = open_db();
    let path = write_index(&dir, two_files_with_a_local_each());
    let dry = ingest_scip_opts(&db, &path, IngestOptions { dry_run: true }).unwrap();
    let real = ingest_scip(&db, &path).unwrap();

    assert_eq!(dry.total_edges(), real.total_edges());
    assert_eq!(dry.symbol_count, real.symbol_count);
    assert_eq!(
        db.graph_index_ref().unwrap().edge_count(),
        real.total_edges()
    );
}
