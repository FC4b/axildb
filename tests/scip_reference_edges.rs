//! What a reference inside a function becomes: a `calls` edge to something
//! callable, a `references` edge to another of the project's symbols, or
//! nothing.

#![cfg(feature = "scip")]

use axildb::{Axil, Direction};
use axildb::graph::AxilBuilderGraphExt;
use axildb::scip::proto::{self, symbol_role};
use axildb::scip::{ingest_scip, IngestReport, EDGE_CALLS, EDGE_REFERENCES};
use prost::Message;

const HANDLE: &str = "rust-analyzer cargo app 0.1.0 api/handle().";
const LOGIN: &str = "rust-analyzer cargo app 0.1.0 auth/login().";
const CONFIG: &str = "rust-analyzer cargo app 0.1.0 config/Config#";
const PORT: &str = "rust-analyzer cargo app 0.1.0 config/Config#port.";
const SPAWN: &str = "rust-analyzer cargo tokio 1.40.0 task/spawn().";
const JOIN_HANDLE: &str = "rust-analyzer cargo tokio 1.40.0 task/JoinHandle#";
const STRING: &str =
    "rust-analyzer cargo alloc https://github.com/rust-lang/rust/library/alloc string/String#";

fn occurrence(symbol: &str, line: i32, roles: i32, body: Vec<i32>) -> proto::Occurrence {
    proto::Occurrence {
        range: vec![line, 4, 10],
        symbol: symbol.into(),
        symbol_roles: roles,
        enclosing_range: body,
        ..Default::default()
    }
}

fn def(symbol: &str, first: i32, last: i32) -> proto::Occurrence {
    occurrence(
        symbol,
        first,
        symbol_role::DEFINITION,
        vec![first, 0, last, 0],
    )
}

fn reference(symbol: &str, line: i32) -> proto::Occurrence {
    occurrence(symbol, line, symbol_role::READ_ACCESS, vec![])
}

fn doc(path: &str, occurrences: Vec<proto::Occurrence>) -> proto::Document {
    proto::Document {
        language: "Rust".into(),
        relative_path: path.into(),
        occurrences,
        ..Default::default()
    }
}

/// Ingest `documents` into an empty database and return the report with every
/// `(edge, to, confidence)` that leaves `handle`.
fn edges_from_handle(
    documents: Vec<proto::Document>,
) -> (IngestReport, Vec<(String, String, String)>) {
    let dir = tempfile::tempdir().unwrap();
    ingest_into(&open_db(&dir), &dir, documents)
}

fn open_db(dir: &tempfile::TempDir) -> Axil {
    Axil::open(dir.path().join("t.axil"))
        .with_graph_engine()
        .unwrap()
        .build()
        .unwrap()
}

fn ingest_into(
    db: &Axil,
    dir: &tempfile::TempDir,
    documents: Vec<proto::Document>,
) -> (IngestReport, Vec<(String, String, String)>) {
    let index = proto::Index {
        documents,
        ..Default::default()
    };
    let path = dir.path().join("index.scip");
    std::fs::write(&path, index.encode_to_vec()).unwrap();
    let report = ingest_scip(db, &path).unwrap();

    let symbol = |id: &axildb::RecordId| {
        let record = db.get(id).unwrap().unwrap();
        record.data["canonical_id"].as_str().map(str::to_string)
    };
    let handle = db
        .list("_entities")
        .unwrap()
        .into_iter()
        .find(|r| r.data["canonical_id"] == HANDLE)
        .unwrap();
    let mut edges: Vec<_> = db
        .graph_index_ref()
        .unwrap()
        .edges(handle.id, None, Direction::Out)
        .unwrap()
        .into_iter()
        .filter_map(|e| {
            let confidence = e.properties["confidence"].as_str().unwrap().to_string();
            Some((e.edge_type, symbol(&e.to)?, confidence))
        })
        .collect();
    edges.sort();
    (report, edges)
}

fn edge(edge_type: &str, to: &str, confidence: &str) -> (String, String, String) {
    (edge_type.into(), to.into(), confidence.into())
}

#[test]
fn calls_reach_functions_and_references_reach_the_projects_own_symbols() {
    let (report, edges) = edges_from_handle(vec![
        doc(
            "src/api.rs",
            vec![
                def(HANDLE, 1, 20),
                reference(LOGIN, 2),
                reference(CONFIG, 3),
                reference(PORT, 4),
                reference(SPAWN, 5),
                reference(JOIN_HANDLE, 6),
                reference(STRING, 7),
                reference("local 1", 8),
                // Highlight syntax, name nothing.
                occurrence("", 9, 0, vec![]),
                def("", 10, 11),
                // Outside any definition: nothing to start an edge from.
                reference(LOGIN, 30),
                reference(STRING, 31),
            ],
        ),
        doc("src/auth.rs", vec![def(LOGIN, 1, 5)]),
        doc("src/config.rs", vec![def(CONFIG, 1, 5), def(PORT, 2, 3)]),
    ]);

    assert_eq!(
        edges,
        [
            edge(EDGE_CALLS, LOGIN, "heuristic"),
            edge(EDGE_CALLS, SPAWN, "heuristic"),
            edge(EDGE_REFERENCES, CONFIG, "heuristic"),
            edge(EDGE_REFERENCES, PORT, "heuristic"),
        ]
    );
    assert_eq!(
        (
            report.calls_edges,
            report.references_edges,
            report.skipped_references
        ),
        (2, 2, 3)
    );
    // The skipped ones leave no node behind either.
    assert_eq!(report.entities_created, 5);
}

#[test]
fn a_stated_reference_keeps_its_confidence_over_an_inferred_one() {
    // The index both states `handle -> Config` as a relationship and has
    // `handle` name `Config` in its body. It is one edge, and it is stated.
    let mut api = doc("src/api.rs", vec![def(HANDLE, 1, 20), reference(CONFIG, 3)]);
    api.symbols = vec![proto::SymbolInformation {
        symbol: HANDLE.into(),
        relationships: vec![proto::Relationship {
            symbol: CONFIG.into(),
            is_reference: true,
            ..Default::default()
        }],
        ..Default::default()
    }];
    let config = doc("src/config.rs", vec![def(CONFIG, 1, 5)]);
    let (_, edges) = edges_from_handle(vec![api, config]);
    assert_eq!(edges, [edge(EDGE_REFERENCES, CONFIG, "direct")]);
}

#[test]
fn a_symbol_the_index_only_lists_is_still_the_projects_own() {
    // Some indexers describe a generated symbol without a place that defines it.
    let mut config = doc("src/config.rs", vec![]);
    config.symbols = vec![proto::SymbolInformation {
        symbol: CONFIG.into(),
        ..Default::default()
    }];
    let (_, edges) = edges_from_handle(vec![
        doc("src/api.rs", vec![def(HANDLE, 1, 20), reference(CONFIG, 3)]),
        config,
    ]);

    assert_eq!(edges, [edge(EDGE_REFERENCES, CONFIG, "heuristic")]);
}
