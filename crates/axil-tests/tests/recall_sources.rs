//! Recall's sources and the strategy lists that mask them.
//!
//! - Masking a source off ranks as recall does on a database without that
//!   engine; `recall` (every source) is plain recall.
//! - `graph` adds the records linked to what the searches found, so a list
//!   naming it without `vector` or `fts` is refused; `time` alone answers with
//!   the span's records, and without it a span filters nothing.
//! - `ask --strategy` answers with recall under that mask: the same records,
//!   order and scores. No second fusion.

use std::sync::Arc;

use axil_core::scoring::QtcConfig;
use axil_core::{Axil, RecallConfig, RecallSources, TextEmbedder};
use axil_graph::GraphEngine;
use axil_timeseries::AxilBuilderTimeSeriesExt;
use axil_vector::VectorEngine;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

const DIMS: usize = 32;

/// Bag of words: each word hashes to a dimension, so cosines follow word
/// overlap.
struct Bag;

impl TextEmbedder for Bag {
    fn embed(&self, text: &str) -> axil_core::Result<Vec<f32>> {
        let mut v = vec![0.0f32; DIMS];
        for word in text.split_whitespace() {
            let w = word
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            v[w.bytes().map(usize::from).sum::<usize>() % DIMS] += 1.0;
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            v.iter_mut().for_each(|x| *x /= norm);
        }
        Ok(v)
    }
}

#[derive(Clone, Copy)]
struct Engines {
    vector: bool,
    fts: bool,
    graph: bool,
    ts: bool,
}

const ALL_ENGINES: Engines = Engines {
    vector: true,
    fts: true,
    graph: true,
    ts: true,
};

fn open(path: &std::path::Path, e: Engines) -> Axil {
    let mut builder = Axil::open(path);
    if e.vector {
        builder = builder
            .with_vector_index(Box::new(VectorEngine::open(path, DIMS).unwrap()))
            .with_embedder(Box::new(Bag));
    }
    if e.fts {
        builder = builder.with_fts_index(Arc::new(axil_fts::FtsEngine::open(path).unwrap()));
    }
    if e.graph {
        builder = builder.with_graph_index(Arc::new(GraphEngine::open(path).unwrap()));
    }
    if e.ts {
        builder = builder.with_timeseries_engine().unwrap();
    }
    builder.build().unwrap()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap()
}

/// The configuration agents recall with, at a fixed `now` so two calls
/// score recency alike.
fn config(sources: RecallSources) -> RecallConfig {
    RecallConfig {
        now: now(),
        qtc: Some(QtcConfig::default()),
        sources,
        ..Default::default()
    }
}

const TOPICS: &[&str] = &[
    "connection pool timeout raised for slow hosts",
    "retry budget for flaky hosts",
    "the release workflow runner cache",
    "auth token refresh retries",
    "vector index rebuild after crash",
    "graph store compaction on close",
    "daemon socket lock and lease",
    "boot context budget for agents",
];

/// A store written with every engine attached: records over two months,
/// some linked, one with a time phrase's span in March.
fn seed(path: &std::path::Path) {
    let db = open(path, ALL_ENGINES);
    let mut ids = Vec::new();
    for (i, topic) in TOPICS.iter().enumerate() {
        for j in 0..6 {
            let at = now() - Duration::days((i * 6 + j) as i64);
            let rec = db
                .insert_at(
                    if j % 2 == 0 { "decisions" } else { "notes" },
                    json!({ "summary": format!("{topic} note{j}") }),
                    at,
                )
                .unwrap();
            ids.push(rec.id);
        }
    }
    for pair in ids.chunks(5) {
        db.relate(&pair[0], "relates_to", &pair[pair.len() - 1], None)
            .unwrap();
    }
}

fn ranked(db: &Axil, query: &str, sources: RecallSources) -> Vec<(String, f32)> {
    db.recall(query, 10, Some(config(sources)))
        .unwrap()
        .into_iter()
        .map(|r| (r.record.id.to_string(), r.score))
        .collect()
}

fn mask(names: &[&str]) -> RecallSources {
    RecallSources::parse(names).unwrap()
}

const QUERIES: &[&str] = &[
    "connection pool timeout",
    "retry hosts",
    "daemon lock",
    "auth token",
];

#[test]
fn a_masked_source_ranks_as_a_database_without_its_engine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mask.axil");
    seed(&path);

    // Every engine attached, each mask in turn.
    let full = open(&path, ALL_ENGINES);
    let masked: Vec<Vec<Vec<(String, f32)>>> = [
        mask(&["vector"]),
        mask(&["fts"]),
        mask(&["vector", "fts"]),
        mask(&["vector", "fts", "graph"]),
        mask(&["fts", "graph"]),
        mask(&["vector", "graph"]),
    ]
    .iter()
    .map(|m| QUERIES.iter().map(|q| ranked(&full, q, *m)).collect())
    .collect();
    let all: Vec<_> = QUERIES
        .iter()
        .map(|q| ranked(&full, q, RecallSources::ALL))
        .collect();
    let plain: Vec<_> = QUERIES
        .iter()
        .map(|q| {
            full.recall(
                q,
                10,
                Some(RecallConfig {
                    now: now(),
                    qtc: Some(QtcConfig::default()),
                    ..Default::default()
                }),
            )
            .unwrap()
            .into_iter()
            .map(|r| (r.record.id.to_string(), r.score))
            .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(all, plain, "`recall` is every source: plain recall");
    drop(full);

    let only = |vector, fts, graph| Engines {
        vector,
        fts,
        graph,
        ts: false,
    };
    for (engines, got) in [
        only(true, false, false),
        only(false, true, false),
        only(true, true, false),
        only(true, true, true),
        only(false, true, true),
        only(true, false, true),
    ]
    .into_iter()
    .zip(&masked)
    {
        let db = open(&path, engines);
        let expected: Vec<_> = QUERIES
            .iter()
            .map(|q| ranked(&db, q, RecallSources::ALL))
            .collect();
        assert!(!expected.iter().all(Vec::is_empty));
        assert_eq!(got, &expected);
    }
}

#[test]
fn graph_alone_is_refused_and_time_alone_answers_with_the_span() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alone.axil");
    seed(&path);
    let db = open(&path, ALL_ENGINES);

    for alone in [&["graph"][..], &["graph", "time"]] {
        let err = RecallSources::parse(alone).unwrap_err();
        assert!(err.contains("`graph` needs `vector` or `fts`"), "{err}");
    }
    // A query that names no span: `time` alone has nothing to give.
    assert!(ranked(&db, "connection pool timeout", mask(&["time"])).is_empty());

    let inside = |hits: &[(String, f32)]| -> Vec<bool> {
        hits.iter()
            .map(|(id, _)| {
                let record = db
                    .get(&axil_core::RecordId::from_string(id).unwrap())
                    .unwrap()
                    .unwrap();
                record.created_at >= now() - Duration::days(3)
            })
            .collect()
    };

    // Records from the last three days, by the scorer's order, without a
    // search: the span is the only source.
    let span = ranked(&db, "anything from the last 3 days", mask(&["time"]));
    assert!(!span.is_empty());
    assert!(inside(&span).iter().all(|i| *i));

    // Without `time`, the span keeps nothing out; with it, only the span.
    let query = "retry hosts in the last 3 days";
    let unfiltered = ranked(&db, query, mask(&["vector", "fts"]));
    assert!(inside(&unfiltered).iter().any(|i| !i));
    let filtered = ranked(&db, query, mask(&["vector", "fts", "time"]));
    assert!(!filtered.is_empty());
    assert!(inside(&filtered).iter().all(|i| *i));
}

#[test]
fn ask_with_a_strategy_list_is_recall_under_that_mask() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ask.axil");
    seed(&path);
    let db = open(&path, ALL_ENGINES);
    for list in [
        vec!["vector"],
        vec!["fts"],
        vec!["vector", "fts", "graph", "time"],
        vec!["recall"],
    ] {
        for query in QUERIES {
            let asked = axil_indexer::ask_with_strategies(&db, query, 5, &list).unwrap();
            let asked: Vec<String> = asked
                .results
                .iter()
                .map(|v| v["id"].as_str().unwrap().to_string())
                .collect();
            // The configuration every ask route uses.
            let cfg = RecallConfig {
                qtc: Some(QtcConfig::default()),
                dedup: axil_core::DedupConfig {
                    enabled: true,
                    ..Default::default()
                },
                sources: mask(&list),
                ..Default::default()
            };
            let recalled: Vec<String> = db
                .recall(query, 5, Some(cfg))
                .unwrap()
                .into_iter()
                .map(|r| r.record.id.to_string())
                .collect();
            assert_eq!(asked, recalled, "{list:?} {query}");
        }
    }
}

#[test]
fn ask_names_the_sources_each_result_and_the_answer_owe_something_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("owed.axil");
    seed(&path);
    let db = open(&path, ALL_ENGINES);
    let order = ["vector", "fts", "graph", "time"];

    // One source on: every result came from it, and it is all the answer
    // owes anything to.
    for only in ["vector", "fts"] {
        let asked = axil_indexer::ask_with_strategies(&db, "retry hosts", 5, &[only]).unwrap();
        assert!(!asked.results.is_empty(), "{only}");
        for result in &asked.results {
            assert_eq!(result["strategy"], only, "{only}");
        }
        assert_eq!(asked.strategies_used, vec![only]);
    }

    // Every source on, a query that names no span: `time` gave nothing, so
    // it is not listed, and the list is what the results name.
    let asked = axil_indexer::ask_with_strategies(&db, "retry hosts", 5, &["recall"]).unwrap();
    assert!(!asked.results.is_empty());
    let mut named: Vec<&str> = Vec::new();
    for result in &asked.results {
        let label = result["strategy"].as_str().unwrap();
        for name in label.split('+') {
            assert!(order[..3].contains(&name), "{label}");
            if !named.contains(&name) {
                named.push(name);
            }
        }
    }
    named.sort_by_key(|n| order.iter().position(|o| o == n));
    assert_eq!(asked.strategies_used, named);

    // `time` alone, a query naming a span: the span's records, owed to it.
    // (`ask` recalls at the real clock, so the span names dates.)
    let asked =
        axil_indexer::ask_with_strategies(&db, "anything in April 2026", 5, &["time"]).unwrap();
    assert!(!asked.results.is_empty());
    for result in &asked.results {
        assert_eq!(result["strategy"], "time");
    }
    assert_eq!(asked.strategies_used, vec!["time"]);
}
