//! What the SCIP-derived code graph actually holds.
//!
//! Edge counts alone don't show whether the graph is any good: a `calls` edge
//! to `String`, or to a node that several files' unrelated local variables
//! share, counts the same as a real call. This reports what the edges point
//! at, how many entities are really document-local symbols, which nodes are
//! hubs, how many bytes each table of the graph file stores, and how long it
//! takes to open the graph and to read from it.
//!
//! Usage:
//!   # a fresh ingest into an empty database: what today's code produces
//!   cargo run --release -p axil-scip --example graph_quality -- --fresh <index.scip>...
//!
//!   # an existing database: what is in there now, old edges included
//!   cargo run --release -p axil-scip --example graph_quality -- --db <memory.axil>
//!
//!   # a made-up project of about that many edges, ingested twice: what a
//!   # size no index at hand has costs, and what looking at it again costs
//!   cargo run --release -p axil-scip --example graph_quality -- --generated 2000000
//!
//! `--db` copies the database into a temporary directory and reads the copy,
//! so the source is never opened. It stops if another process has the files
//! open (on Windows) or changed one while they were being copied, because the
//! records and the edges would then be from different moments; run it again.
//! Let nothing else write to the database meanwhile: a writer that is between
//! its two files for as long as the copy takes goes unnoticed.
//!
//! A symbol counts as the project's own if a stored edge says where it is
//! defined. The few that an index lists without a definition count as external.
//!
//! An edge names the project its index describes: relative to the repository,
//! or by its full path if the database is outside of it, as that of `--fresh`
//! always is. So there an edge takes as many bytes more as that path is long.
//!
//! The times are of a file that has just been read as a whole, so it is in the
//! system's cache as far as it fits there.
//!
//! Prints one JSON object on stdout; progress goes to stderr.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use axil_core::{companion_path, Axil, Direction, RecordId};
use axil_graph::AxilBuilderGraphExt;
use axil_scip::{
    ingest_scip, neighborhood, proto, EDGE_CALLS, EDGE_DEFINED_IN, EDGE_IMPLEMENTS,
    EDGE_REFERENCES, EDGE_TYPE_OF, TABLE_ENTITIES,
};
use prost::Message;
use redb::{Database, MultimapTableHandle, ReadableDatabase, ReadableTableMetadata, TableHandle};
use serde_json::{json, Value};

const HUBS: usize = 10;

/// How often everything that is timed is done.
const ROUNDS: usize = 5;
/// How many symbols to look up, evenly spread over the stored ones.
const LOOKUPS: usize = 500;

/// The kind of thing a SCIP symbol names, from its last descriptor.
///
/// Kept apart from the ingest's own classification on purpose: a probe that
/// shares code with what it measures can't catch that code being wrong.
fn kind(symbol: &str) -> &'static str {
    if symbol.starts_with("local ") {
        "local"
    } else if symbol.starts_with("provisional:") {
        "provisional"
    } else if symbol.ends_with(").") {
        // A term whose name ends in `)` is backtick-escaped, so this is
        // always a method descriptor: `name().` or `name(+1).`.
        "function"
    } else {
        match symbol.chars().last() {
            Some('!') => "macro",
            Some('#') => "type",
            Some('.') => "term",
            Some('/') => "namespace",
            Some(':') => "meta",
            Some(']') => "type_parameter",
            Some(')') => "parameter",
            _ => "other",
        }
    }
}

/// What a kind would become if `calls` meant only calls: a call, a reference
/// worth keeping when it stays inside the project, or nothing.
fn proposed(kind: &str, in_project: bool) -> &'static str {
    match (kind, in_project) {
        ("function" | "macro", _) => "calls",
        ("type" | "term" | "meta" | "other", true) => "references",
        _ => "dropped",
    }
}

fn mb(bytes: u64) -> f64 {
    (bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0
}

fn pct(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    (part as f64 / whole as f64 * 1000.0).round() / 10.0
}

/// `{name: {edges, percent}}`, for a breakdown of `whole`.
fn shares(counts: &BTreeMap<&str, u64>, whole: u64) -> Value {
    counts
        .iter()
        .map(|(k, n)| {
            (
                k.to_string(),
                json!({ "edges": n, "percent": pct(*n, whole) }),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn open(path: &Path) -> Axil {
    Axil::open(path)
        .with_graph_engine()
        .expect("open graph store")
        .build()
        .expect("open database")
}

/// Live and total bytes of every table in the graph file. The database must
/// be closed: redb gives a file to one handle at a time. Call it before
/// [`open`], which builds the adjacency tables a store may not have yet.
fn storage(db_path: &Path) -> Value {
    let path = companion_path(db_path, ".graph");
    let file = std::fs::metadata(&path).expect("metadata").len();
    let db = Database::open(&path).expect("open graph file");
    let txn = db.begin_read().expect("begin read");
    let mut tables = serde_json::Map::new();
    let mut live = 0;
    let mut add = |name: String, stats: redb::TableStats| {
        live += stats.stored_bytes();
        tables.insert(
            name,
            json!({
                "live_mb": mb(stats.stored_bytes()),
                "fragmented_mb": mb(stats.fragmented_bytes()),
            }),
        );
    };
    for t in txn.list_tables().expect("list tables") {
        let name = t.name().to_string();
        let stats = txn.open_untyped_table(t).and_then(|t| Ok(t.stats()?));
        add(name, stats.expect("table stats"));
    }
    for t in txn.list_multimap_tables().expect("list multimap tables") {
        let name = t.name().to_string();
        let stats = txn
            .open_untyped_multimap_table(t)
            .and_then(|t| Ok(t.stats()?));
        add(name, stats.expect("table stats"));
    }
    json!({ "live_mb": mb(live), "file_mb": mb(file), "tables": tables })
}

/// A name for a node that isn't a symbol: its table, and its path if it has one.
fn label(db: &Axil, id: &str) -> String {
    let record = RecordId::from_string(id)
        .ok()
        .and_then(|id| db.get(&id).ok().flatten());
    match record {
        Some(r) => match r.data.get("path").and_then(Value::as_str) {
            Some(path) => format!("{}: {path}", r.table),
            None => format!("{}: {id}", r.table),
        },
        None => id.to_string(),
    }
}

fn graph(db: &Axil) -> Value {
    let gi = db.graph_index_ref().expect("graph index");
    let mut symbols: HashMap<String, String> = HashMap::new();
    for r in db.list(TABLE_ENTITIES).expect("list entities") {
        if let Some(cid) = r.data.get("canonical_id").and_then(Value::as_str) {
            symbols.insert(r.id.to_string(), cid.to_string());
        }
    }
    let local_aliases = db
        .list(axil_core::SCIP_ALIAS_TABLE)
        .unwrap_or_default()
        .iter()
        .filter(|r| {
            r.data
                .get("canonical_id")
                .and_then(Value::as_str)
                .is_some_and(|c| c.starts_with("local "))
        })
        .count();

    let mut sources: Vec<_> = gi
        .all_edge_ids()
        .expect("list edges")
        .into_iter()
        .map(|(_, from, _)| from)
        .collect();
    sources.sort();
    sources.dedup();

    let mut by_type: BTreeMap<String, u64> = BTreeMap::new();
    let mut degree: HashMap<String, u64> = HashMap::new();
    let mut files_of: HashMap<String, HashSet<String>> = HashMap::new();
    let mut calls: Vec<(String, String)> = Vec::new();
    for from in sources {
        for e in gi.edges(from, None, Direction::Out).expect("edges") {
            let (from, to) = (e.from.to_string(), e.to.to_string());
            *degree.entry(from.clone()).or_default() += 1;
            *degree.entry(to.clone()).or_default() += 1;
            match e.edge_type.as_str() {
                EDGE_DEFINED_IN => {
                    files_of.entry(from).or_default().insert(to);
                }
                EDGE_CALLS => calls.push((from, to)),
                _ => {}
            }
            *by_type.entry(e.edge_type).or_default() += 1;
        }
    }

    let total = calls.len() as u64;
    let mut targets: BTreeMap<&str, u64> = BTreeMap::new();
    let mut scopes: BTreeMap<&str, u64> = BTreeMap::new();
    let mut verdicts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut from_local = 0u64;
    let mut project_calls = 0u64;
    // Per local-variable node: its callers' count and the files they are in.
    let mut locals: HashMap<&str, (u64, HashSet<&str>)> = HashMap::new();
    for (from, to) in &calls {
        let k = kind(symbols.get(to).map_or("", String::as_str));
        // SCIP gives a symbol the index defines a Definition occurrence,
        // which the ingest turns into a `defined_in` edge.
        let in_project = files_of.contains_key(to);
        *targets.entry(k).or_default() += 1;
        *scopes
            .entry(if in_project { "project" } else { "external" })
            .or_default() += 1;
        *verdicts.entry(proposed(k, in_project)).or_default() += 1;
        project_calls += u64::from(in_project && matches!(k, "function" | "macro"));
        from_local += u64::from(symbols.get(from).is_some_and(|s| kind(s) == "local"));
        if k == "local" {
            let entry = locals.entry(to).or_default();
            entry.0 += 1;
            // A caller several files define (another shared local) doesn't
            // say which of them this call is in, so it is no evidence.
            if let Some(files) = files_of.get(from).filter(|f| f.len() == 1) {
                entry.1.extend(files.iter().map(String::as_str));
            }
        }
    }
    let shared: Vec<_> = locals.values().filter(|(_, f)| f.len() > 1).collect();

    let mut hubs: Vec<_> = degree.into_iter().collect();
    hubs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let hubs: Vec<Value> = hubs
        .iter()
        .take(HUBS)
        .map(|(id, n)| {
            let name = symbols.get(id).cloned().unwrap_or_else(|| label(db, id));
            json!({ "degree": n, "node": name })
        })
        .collect();

    json!({
        "edges": by_type.values().sum::<u64>(),
        "edges_by_type": by_type,
        "entities": symbols.len(),
        "local_entities": symbols.values().filter(|s| kind(s) == "local").count(),
        "local_aliases": local_aliases,
        "calls": {
            "total": total,
            "by_target_kind": shares(&targets, total),
            "by_target_scope": shares(&scopes, total),
            "to_project_function_or_macro": { "edges": project_calls, "percent": pct(project_calls, total) },
            "credited_to_a_local": { "edges": from_local, "percent": pct(from_local, total) },
            "if_calls_meant_calls": shares(&verdicts, total),
        },
        "local_nodes_called": {
            "nodes": locals.len(),
            "shared_by_several_files": shared.len(),
            "edges_to_shared": shared.iter().map(|(n, _)| n).sum::<u64>(),
            "most_files_sharing_one": shared.iter().map(|(_, f)| f.len()).max().unwrap_or(0),
        },
        "hubs": hubs,
    })
}

/// Copy the database and its graph file to `to`, or say why the copy can't be
/// trusted.
fn copy_database(from: &Path, to: &Path) -> Result<(), String> {
    let files = [
        (from.to_path_buf(), to.to_path_buf()),
        (companion_path(from, ".graph"), companion_path(to, ".graph")),
    ];
    let state = || -> std::io::Result<Vec<_>> {
        files
            .iter()
            .map(|(f, _)| std::fs::metadata(f).and_then(|m| Ok((m.len(), m.modified()?))))
            .collect()
    };
    let before = state().map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    for (f, t) in &files {
        eprintln!("copying {}", f.display());
        std::fs::copy(f, t)
            .map_err(|e| format!("cannot copy {}: {e} (is axil running?)", f.display()))?;
    }
    if state().map_err(|e| e.to_string())? != before {
        return Err("the database changed while it was being copied".into());
    }
    Ok(())
}

/// The index of a made-up project that gives about `edges` edges, at close
/// to the edges per symbol and the share of calls Axil's own index has.
fn generated(edges: usize) -> proto::Index {
    const FUNCTIONS: usize = 20;
    const TYPES: usize = 4;
    const CALLS: usize = 5;
    const USES: usize = 2;
    const LINES: usize = 30;
    let files = (edges / (FUNCTIONS * (1 + CALLS + USES) + TYPES)).max(1);

    let module = |file: usize| {
        format!(
            "rust-analyzer cargo made-up 1.0.0 area{}/file{file}",
            file / 50
        )
    };
    let function = |file: usize, n: usize| format!("{}/do_step_{n}().", module(file));
    let type_ = |file: usize, n: usize| format!("{}/Thing{n}#", module(file));
    // The same project on every run, so that two runs can be compared.
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut pick = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };

    let documents = (0..files)
        .map(|file| {
            let mut occurrences = Vec::new();
            let mut symbols = Vec::new();
            let mut define = |symbol: String, line: usize, lines: usize| {
                symbols.push(proto::SymbolInformation {
                    symbol: symbol.clone(),
                    ..Default::default()
                });
                proto::Occurrence {
                    range: vec![line as i32, 3, 12],
                    enclosing_range: vec![line as i32, 0, (line + lines) as i32, 1],
                    symbol,
                    symbol_roles: proto::symbol_role::DEFINITION,
                    ..Default::default()
                }
            };
            for n in 0..FUNCTIONS {
                let line = n * LINES;
                occurrences.push(define(function(file, n), line, LINES - 2));
                for used in 0..CALLS + USES {
                    let symbol = match used < CALLS {
                        true => function(pick(files), pick(FUNCTIONS)),
                        false => type_(pick(files), pick(TYPES)),
                    };
                    occurrences.push(proto::Occurrence {
                        range: vec![(line + 1 + used) as i32, 8, 20],
                        symbol,
                        ..Default::default()
                    });
                }
            }
            for n in 0..TYPES {
                occurrences.push(define(type_(file, n), (FUNCTIONS + n) * LINES, 5));
            }
            proto::Document {
                language: "Rust".into(),
                relative_path: format!("src/area{}/file{file}.rs", file / 50),
                occurrences,
                symbols,
                ..Default::default()
            }
        })
        .collect();
    proto::Index {
        documents,
        ..Default::default()
    }
}

/// The lowest and the highest of the times one thing took, in milliseconds.
fn range(times: &[f64]) -> Value {
    let round = |ms: f64| (ms * 100.0).round() / 100.0;
    let low = times.iter().copied().fold(f64::INFINITY, f64::min);
    let high = times.iter().copied().fold(0.0, f64::max);
    json!([round(low), round(high)])
}

/// How long opening the graph and reading from it takes: one symbol's edges,
/// the two steps around one that `recall-for-entity --depth 2` takes, and every edge,
/// which an ingest reads to find what has changed.
fn times(db_path: &Path) -> Value {
    let ms = |start: Instant| start.elapsed().as_secs_f64() * 1000.0;
    let mut opens = Vec::new();
    // Once more than is reported: the first open after entities were stored
    // for the first time looks at each of them, and no later one does.
    for _ in 0..=ROUNDS {
        let start = Instant::now();
        let db = open(db_path);
        // The graph is opened by the first question to it.
        db.graph_index_ref().expect("graph index").edge_count();
        opens.push(ms(start));
    }
    let first = opens.remove(0);

    let db = open(db_path);
    let gi = db.graph_index_ref().expect("graph index");
    let symbols = db.list(TABLE_ENTITIES).expect("list entities");
    let sample: Vec<&RecordId> = symbols
        .iter()
        .step_by(symbols.len().div_ceil(LOOKUPS).max(1))
        .map(|row| &row.id)
        .collect();
    let followed = [EDGE_CALLS, EDGE_REFERENCES, EDGE_IMPLEMENTS, EDGE_TYPE_OF];
    let (mut whole, mut mean, mut median, mut p95) = (vec![], vec![], vec![], vec![]);
    for _ in 0..ROUNDS {
        let start = Instant::now();
        gi.for_each_edge(&mut |edge| {
            std::hint::black_box(edge);
        })
        .expect("read every edge");
        whole.push(ms(start));
        if sample.is_empty() {
            continue;
        }

        let start = Instant::now();
        for id in &sample {
            let edges = gi.edges((*id).clone(), None, Direction::Both);
            std::hint::black_box(edges.expect("edges"));
        }
        mean.push(ms(start) / sample.len() as f64);

        let mut steps: Vec<f64> = sample
            .iter()
            .map(|id| {
                let start = Instant::now();
                let reached = neighborhood(&db, std::slice::from_ref(*id), &followed, 2);
                std::hint::black_box(reached.expect("neighborhood"));
                ms(start)
            })
            .collect();
        steps.sort_by(f64::total_cmp);
        median.push(steps[steps.len() / 2]);
        p95.push(steps[steps.len() * 95 / 100]);
    }
    let mut out = json!({
        "rounds": ROUNDS,
        "symbols_looked_up": sample.len(),
        "first_open_ms": first.round(),
        "open_ms": range(&opens),
        "every_edge_ms": range(&whole),
    });
    if !sample.is_empty() {
        out["edges_of_one_symbol_mean_ms"] = range(&mean);
        out["two_steps_median_ms"] = range(&median);
        out["two_steps_p95_ms"] = range(&p95);
    }
    out
}

fn usage() -> ! {
    eprintln!(
        "usage: graph_quality --fresh <index.scip>... | --db <memory.axil> | --generated <edges>"
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mode, paths) = args.split_first().unwrap_or_else(|| usage());
    let mut paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    if paths.is_empty() {
        usage();
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("probe.axil");
    if mode == "--generated" {
        let edges = paths[0].to_str().and_then(|n| n.parse().ok());
        let index = generated(edges.unwrap_or_else(|| usage()));
        let path = dir.path().join("generated.scip");
        std::fs::write(&path, index.encode_to_vec()).expect("write the index");
        paths = vec![path.clone(), path];
    }

    let mut out = json!({ "mode": mode.trim_start_matches('-') });
    match mode.as_str() {
        "--fresh" | "--generated" => {
            let db = open(&db_path);
            let mut ingests = Vec::new();
            for p in &paths {
                eprintln!("ingesting {}", p.display());
                let start = Instant::now();
                let report = ingest_scip(&db, p).expect("ingest");
                ingests.push(json!({
                    "input": p.file_name().map(|n| n.to_string_lossy()),
                    "input_bytes": std::fs::metadata(p).expect("metadata").len(),
                    "seconds": (start.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                    "report": report,
                }));
            }
            out["ingests"] = ingests.into();
        }
        "--db" if paths.len() == 1 => {
            if let Err(e) = copy_database(&paths[0], &db_path) {
                eprintln!("{e}; run it again");
                // `exit` runs no destructors, and what was copied is large.
                drop(dir);
                std::process::exit(1);
            }
        }
        _ => usage(),
    }
    out["storage"] = storage(&db_path);
    eprintln!("reading the graph");
    out["times"] = times(&db_path);
    out["graph"] = graph(&open(&db_path));
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
}
