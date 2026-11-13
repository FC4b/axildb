//! Recall's candidate sources on small, hand-built stores, and recall
//! latency on a synthetic one, for comparing builds of the recall core.
//!
//! Subcommands (each prints one JSON object per line):
//!
//! - `scenarios`, `scenarios2`: ranking scenarios with a bag-of-words
//!   embedder (cosines follow word overlap): linked and in-span records
//!   with and without evidence, stores without vectors, a hub with more
//!   links than recall looks at, a keyword inside a longer word.
//! - `spans`: what a record a span or a link reached is measured against
//!   before it joins (a rare and a common query word, a hit the filters
//!   drop, one weak hit inside the span, the read cap, a link holding two
//!   of three words); and, ranked in the top 20, the only hit inside the
//!   span holding one common word, an answer holding two of three words
//!   beyond both searches' reach, span questions without a keyword or with
//!   one no hit holds, and a hub hit holding both query words or only the
//!   common one, linked to fresh records holding the common one.
//! - `bge` (feature `bge`): the same questions under bge-small, whose
//!   cosines between unrelated texts are far from 0.
//! - `edges` (feature `edges`): the index calls recall's sources use, at
//!   their edges.
//! - `build <dir> <n>` then `query <dir> <iters> <label>`: a store of `n`
//!   records (with a hub of 3,000 links), and recall latency on it.
//!
//! Built against older commits too: without features it needs only the
//! recall API of the base the sources were added to; `sources` adds the
//! source mask (and the mask-against-missing-engine check), `joined` the
//! `joined_via` explanation, `edges` the index calls.
//!
//! ```text
//! cargo run --release --manifest-path benchmarks/recall-sources-probe/Cargo.toml \
//!     --features edges,bge -- scenarios2
//! ```
use std::time::Instant;

use axil_core::scoring::{DedupConfig, QtcConfig};
use axil_core::{Axil, RecallConfig, RecordId, ScoreWeights, TextEmbedder};
use axil_fts::AxilBuilderFtsExt;
use axil_graph::AxilBuilderGraphExt;
use axil_timeseries::AxilBuilderTimeSeriesExt;
use axil_vector::VectorEngine;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

const DIMS: usize = 384;

struct HashBag;

impl TextEmbedder for HashBag {
    fn embed(&self, text: &str) -> axil_core::Result<Vec<f32>> {
        let mut v = vec![0.0f32; DIMS];
        for word in text.split_whitespace() {
            let w = word
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            if w.is_empty() {
                continue;
            }
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in w.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            v[(h % DIMS as u64) as usize] += 1.0;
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

fn open(path: &std::path::Path, e: Engines) -> Axil {
    let mut b = Axil::open(path);
    if e.vector {
        b = b
            .with_vector_index(Box::new(VectorEngine::open(path, DIMS).unwrap()))
            .with_embedder(Box::new(HashBag));
    }
    if e.fts {
        b = b.with_fts_engine().unwrap();
    }
    if e.graph {
        b = b.with_graph_engine().unwrap();
    }
    if e.ts {
        b = b.with_timeseries_engine().unwrap();
    }
    b.build().unwrap()
}

const ALL: Engines = Engines {
    vector: true,
    fts: true,
    graph: true,
    ts: true,
};

fn bench_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 16, 12, 0, 0).unwrap()
}

/// The CLI's default recall config, with a fixed clock.
fn cli_cfg(now: DateTime<Utc>) -> RecallConfig {
    RecallConfig {
        weights: ScoreWeights::with_vector_recency_split(0.7),
        now,
        qtc: Some(QtcConfig::default()),
        dedup: DedupConfig {
            enabled: true,
            completeness_widen: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[(self.next() as usize) % xs.len()]
    }
}

const TOPICS: &[&str] = &[
    "connection pool timeout raised for slow hosts",
    "retry budget for flaky hosts",
    "release workflow runner cache",
    "auth token refresh retries",
    "vector index rebuild after crash",
    "graph store compaction on close",
    "daemon socket lock and lease",
    "boot context budget for agents",
    "schema migration rollback plan",
    "rate limiter burst window",
    "log rotation disk pressure",
    "feature flag cleanup sweep",
    "dependency bump breaking change",
    "test flake on windows runners",
    "memory leak in watcher thread",
    "query planner index choice",
    "embedding model download mirror",
    "session checkpoint resume block",
    "metrics exporter sampling rate",
    "config reload without restart",
];

const ENTITIES: &[&str] = &[
    "AuthService",
    "PoolManager",
    "VectorEngine",
    "GraphStore",
    "DaemonLease",
    "BootContext",
    "RateLimiter",
    "SchemaMigrator",
    "TokenCache",
    "WatcherThread",
    "QueryPlanner",
    "MetricsExporter",
];

const FILLER: &[&str] = &[
    "after", "review", "decided", "because", "latency", "spike", "observed", "staging",
    "production", "rollback", "deploy", "monday", "friday", "team", "agreed", "measure",
    "baseline", "regression", "fixed", "root", "cause", "missing", "guard", "edge",
    "case", "upstream", "patch", "pinned", "version", "tracked", "ticket", "follow",
    "up", "owner", "alert", "threshold", "dashboard", "nightly", "job", "queue",
    "backlog", "worker", "shard", "replica", "lag", "drift", "budget", "quota",
    "limit", "burst", "window", "throttle", "warm", "cold", "cache", "miss",
    "hit", "ratio", "tail", "p95", "median", "outlier", "noise", "signal",
];

fn build(dir: &std::path::Path, n: usize) {
    let path = dir.join("mem.axil");
    let db = open(&path, ALL);
    let now = bench_now();
    let mut rng = Lcg(42);
    let tables = ["decisions", "notes", "context", "errors"];
    let span_secs = 180 * 86_400i64;
    let mut ids: Vec<RecordId> = Vec::with_capacity(n);
    let per_batch = 250;
    let mut i = 0;
    while i < n {
        let table = tables[(i / per_batch) % tables.len()];
        let mut batch = Vec::new();
        for j in i..(i + per_batch).min(n) {
            let topic = rng.pick(TOPICS);
            let ent = rng.pick(ENTITIES);
            let mut words = Vec::new();
            for _ in 0..10 {
                words.push(rng.pick(FILLER));
            }
            let text = format!("{topic} in {ent} {} #{j}", words.join(" "));
            let age = (j as i64 * span_secs) / n as i64 + (rng.next() % 3600) as i64;
            batch.push((json!({ "summary": text }), now - Duration::seconds(age)));
        }
        let recs = db.insert_batch_at(table, batch).unwrap();
        ids.extend(recs.into_iter().map(|r| r.id));
        i += per_batch;
    }
    for k in 0..ids.len() {
        for _ in 0..2 {
            let other = (rng.next() as usize) % ids.len();
            if other != k {
                let _ = db.relate(&ids[k], "relates_to", &ids[other], None);
            }
        }
    }
    // A hub: one record linked to 3,000 others, the strongest seed for the
    // `hub` query.
    let hub = db
        .insert_at(
            "decisions",
            json!({"summary": "epic tracker for the connection pool timeout hub rollout"}),
            now - Duration::days(2),
        )
        .unwrap();
    for k in 0..3000.min(ids.len()) {
        let _ = db.relate(&hub.id, "tracks", &ids[(k * 7) % ids.len()], None);
    }
    let stats = json!({
        "records": ids.len(),
        "entities": db.list("_entities").map(|v| v.len()).unwrap_or(0),
    });
    println!("{stats}");
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

fn query(dir: &std::path::Path, iters: usize, label: &str) {
    let path = dir.join("mem.axil");
    let db = open(&path, ALL);
    let now = bench_now();
    let queries = [
        ("plain", "connection pool timeout in AuthService"),
        ("span_7d", "connection pool timeout in the last 7 days"),
        ("span_month", "connection pool timeout in September 2026"),
        ("span_all", "connection pool timeout since 2026-01-01"),
        ("hub", "epic tracker for the connection pool timeout hub rollout"),
    ];
    for (name, q) in queries {
        for _ in 0..5 {
            let _ = db.recall(q, 5, Some(cli_cfg(now))).unwrap();
        }
        let mut times = Vec::with_capacity(iters);
        let mut top = Vec::new();
        for _ in 0..iters {
            let t = Instant::now();
            let r = db.recall(q, 5, Some(cli_cfg(now))).unwrap();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            top = r.iter().map(|x| x.record.id.to_string()).collect::<Vec<_>>();
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        println!(
            "{}",
            json!({
                "label": label, "query": name, "iters": iters,
                "p50_ms": (pct(&times, 0.5) * 100.0).round() / 100.0,
                "p95_ms": (pct(&times, 0.95) * 100.0).round() / 100.0,
                "mean_ms": (mean * 100.0).round() / 100.0,
                "top5": top,
            })
        );
    }
}

fn show(db: &Axil, label: &str, q: &str, cfg: RecallConfig, k: usize) {
    let r = db.recall(q, k, Some(cfg)).unwrap();
    let rows: Vec<String> = r
        .iter()
        .map(|x| {
            format!(
                "{:.3} {}",
                x.score,
                x.record.data["summary"].as_str().unwrap_or("?")
            )
        })
        .collect();
    println!("{}", json!({ "scenario": label, "query": q, "results": rows }));
}

fn scenarios() {
    let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
    let cfg = || RecallConfig {
        now,
        ..cli_cfg(now)
    };

    // A: a linked record with no relevance flips the span filter.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.axil");
        let db = open(
            &path,
            Engines {
                vector: true,
                fts: true,
                graph: true,
                ts: false,
            },
        );
        for i in 0..200 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("connection alpha{i} beta{i} gamma{i} delta{i} eps{i}") }),
                Utc.with_ymd_and_hms(2026, 4, 2, 9, 0, 0).unwrap(),
            )
            .unwrap();
        }
        let best = db
            .insert_at(
                "decisions",
                json!({"summary": "connection pool timeout"}),
                Utc.with_ymd_and_hms(2026, 4, 3, 9, 0, 0).unwrap(),
            )
            .unwrap();
        db.insert_at(
            "decisions",
            json!({"summary": "pool timeout raised for slow hosts"}),
            Utc.with_ymd_and_hms(2026, 4, 4, 9, 0, 0).unwrap(),
        )
        .unwrap();
        let march = db
            .insert_at(
                "context",
                json!({"summary": "quarterly budget offsite agenda"}),
                Utc.with_ymd_and_hms(2026, 3, 20, 9, 0, 0).unwrap(),
            )
            .unwrap();
        show(&db, "A-unlinked", "connection pool timeout in March", cfg(), 5);
        db.relate(&best.id, "relates_to", &march.id, None).unwrap();
        show(&db, "A-linked", "connection pool timeout in March", cfg(), 5);
    }

    // B: no query vector (FTS + graph): a fresh linked record with no
    // match against an old full-text hit.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.axil");
        let db = open(
            &path,
            Engines {
                vector: false,
                fts: true,
                graph: true,
                ts: false,
            },
        );
        let hit = db
            .insert_at(
                "decisions",
                json!({"summary": "connection pool timeout raised to 30s"}),
                now - Duration::days(60),
            )
            .unwrap();
        for i in 0..20 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("unrelated note number {i} about lunch") }),
                now - Duration::days(i + 1),
            )
            .unwrap();
        }
        let fresh = db
            .insert_at(
                "context",
                json!({"summary": "friday lunch order"}),
                now - Duration::hours(1),
            )
            .unwrap();
        db.relate(&hit.id, "relates_to", &fresh.id, None).unwrap();
        show(&db, "B-fts-graph", "connection pool timeout", cfg(), 5);
    }

    // C: no query vector (FTS + time series): a span query.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.axil");
        let db = open(
            &path,
            Engines {
                vector: false,
                fts: true,
                graph: false,
                ts: true,
            },
        );
        db.insert_at(
            "decisions",
            json!({"summary": "connection pool timeout raised to 30s"}),
            now - Duration::days(20),
        )
        .unwrap();
        for i in 0..50 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("standup notes {i} about the offsite") }),
                now - Duration::hours(i + 1),
            )
            .unwrap();
        }
        show(
            &db,
            "C-fts-ts",
            "connection pool timeout in the last 30 days",
            cfg(),
            5,
        );
    }

    // D: vector store attached, span query: same data as C plus vectors.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.axil");
        let db = open(&path, ALL);
        db.insert_at(
            "decisions",
            json!({"summary": "connection pool timeout raised to 30s"}),
            now - Duration::days(20),
        )
        .unwrap();
        for i in 0..50 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("standup notes {i} about the offsite") }),
                now - Duration::hours(i + 1),
            )
            .unwrap();
        }
        show(
            &db,
            "D-all",
            "connection pool timeout in the last 30 days",
            cfg(),
            5,
        );
    }
}

/// Masked sources against a database opened without those engines, for the
/// combinations the branch's own test does not cover.
#[cfg(feature = "sources")]
fn mask_vs_absent() {
    use axil_core::RecallSources;
    let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.axil");
    {
        let db = open(&path, ALL);
        let mut rng = Lcg(7);
        let mut ids = Vec::new();
        for j in 0..400 {
            let topic = rng.pick(TOPICS);
            let mut words = Vec::new();
            for _ in 0..6 {
                words.push(rng.pick(FILLER));
            }
            let rec = db
                .insert_at(
                    if j % 2 == 0 { "decisions" } else { "notes" },
                    json!({ "summary": format!("{topic} {} n{j}", words.join(" ")) }),
                    now - Duration::hours(j * 7),
                )
                .unwrap();
            ids.push(rec.id);
        }
        for k in 0..ids.len() {
            let other = (rng.next() as usize) % ids.len();
            if other != k {
                db.relate(&ids[k], "relates_to", &ids[other], None).unwrap();
            }
        }
    }
    let queries = [
        "connection pool timeout",
        "retry budget hosts",
        "daemon lock lease",
        "connection pool timeout in the last 30 days",
        "retry budget since March 2026",
    ];
    let cfg = |s: RecallSources| {
        let mut c = cli_cfg(now);
        c.sources = s;
        c
    };
    let ranked = |db: &Axil, q: &str, s: RecallSources| -> Vec<(String, String)> {
        db.recall(q, 10, Some(cfg(s)))
            .unwrap()
            .into_iter()
            .map(|r| (r.record.id.to_string(), format!("{:.6}", r.score)))
            .collect()
    };
    let combos: [(&[&str], Engines); 4] = [
        (&["fts", "graph"], Engines { vector: false, fts: true, graph: true, ts: false }),
        (&["vector", "graph"], Engines { vector: true, fts: false, graph: true, ts: false }),
        (&["fts", "graph", "time"], Engines { vector: false, fts: true, graph: true, ts: true }),
        (&["vector", "fts", "graph"], Engines { vector: true, fts: true, graph: true, ts: false }),
    ];
    for (names, engines) in combos {
        let full = open(&path, ALL);
        let masked: Vec<_> = queries
            .iter()
            .map(|q| ranked(&full, q, RecallSources::parse(names).unwrap()))
            .collect();
        drop(full);
        let partial = open(&path, engines);
        let absent: Vec<_> = queries
            .iter()
            .map(|q| ranked(&partial, q, RecallSources::ALL))
            .collect();
        drop(partial);
        let per_query: Vec<bool> = masked.iter().zip(&absent).map(|(a, b)| a == b).collect();
        println!(
            "{}",
            json!({"scenario": "mask-vs-absent", "mask": names, "equal_per_query": per_query,
                   "lens": masked.iter().map(Vec::len).collect::<Vec<_>>()})
        );
    }
}

fn hash_cos(a: &str, b: &str) -> f32 {
    let x = HashBag.embed(a).unwrap();
    let y = HashBag.embed(b).unwrap();
    x.iter().zip(&y).map(|(p, q)| p * q).sum()
}

fn show_ex(db: &Axil, label: &str, q: &str, cfg: RecallConfig, k: usize) {
    let r = db.recall(q, k, Some(cfg)).unwrap();
    let rows: Vec<String> = r
        .iter()
        .map(|x| {
            let sim = x
                .explanation
                .signals
                .iter()
                .find(|(n, _)| n == "vector_similarity")
                .map_or(-1.0, |(_, v)| *v);
            #[cfg(feature = "joined")]
            let via = x.explanation.joined_via.clone().unwrap_or_else(|| "search".into());
            #[cfg(not(feature = "joined"))]
            let via = String::from("-");
            format!(
                "{:.3} sim={:.3} [{via}] {}",
                x.score,
                sim,
                x.record.data["summary"].as_str().unwrap_or("?")
            )
        })
        .collect();
    println!("{}", json!({ "scenario": label, "query": q, "results": rows }));
}

/// Second round of scenarios (hash embedder).
fn scenarios2() {
    let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
    let cfg = || cli_cfg(now);

    // A2: as A, but the linked March record matches the query faintly (one
    // shared word), so it has evidence; the span must still not flip.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a2.axil");
        let db = open(
            &path,
            Engines { vector: true, fts: true, graph: true, ts: true },
        );
        for i in 0..200 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("connection alpha{i} beta{i} gamma{i} delta{i} eps{i}") }),
                Utc.with_ymd_and_hms(2026, 4, 2, 9, 0, 0).unwrap(),
            )
            .unwrap();
        }
        let best = db
            .insert_at(
                "decisions",
                json!({"summary": "connection pool timeout"}),
                Utc.with_ymd_and_hms(2026, 4, 3, 9, 0, 0).unwrap(),
            )
            .unwrap();
        let march = db
            .insert_at(
                "context",
                json!({"summary": "quarterly budget offsite agenda for the shared pool of slow workers in staging east west north south"}),
                Utc.with_ymd_and_hms(2026, 3, 20, 9, 0, 0).unwrap(),
            )
            .unwrap();
        db.relate(&best.id, "relates_to", &march.id, None).unwrap();
        show_ex(&db, "A2-linked-faint", "connection pool timeout in March", cfg(), 5);
    }

    // C2: no vectors, FTS + ts: a short query keyword ("db") is a substring
    // of words in unrelated records ("feedback").
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c2.axil");
        let db = open(
            &path,
            Engines { vector: false, fts: true, graph: false, ts: true },
        );
        db.insert_at(
            "decisions",
            json!({"summary": "db migration rollback plan approved"}),
            now - Duration::days(20),
        )
        .unwrap();
        for i in 0..50 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("feedback from the standup {i} about the offsite") }),
                now - Duration::hours(i + 1),
            )
            .unwrap();
        }
        show_ex(&db, "C2-substring", "db migration in the last 30 days", cfg(), 5);
    }

    // C3: no vectors, FTS + ts: unrelated in-span notes share one common
    // query word ("raised").
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c3.axil");
        let db = open(
            &path,
            Engines { vector: false, fts: true, graph: false, ts: true },
        );
        db.insert_at(
            "decisions",
            json!({"summary": "connection pool timeout raised to 30s"}),
            now - Duration::days(20),
        )
        .unwrap();
        for i in 0..50 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("standup notes {i}: a concern was raised about the offsite") }),
                now - Duration::hours(i + 1),
            )
            .unwrap();
        }
        show_ex(&db, "C3-one-word", "connection pool timeout raised in the last 30 days", cfg(), 5);
    }

    // H: a hub seed with more than 2,000 links; the one link that matches
    // (faintly) is the oldest. Vector + graph only.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.axil");
        let db = open(
            &path,
            Engines { vector: true, fts: false, graph: true, ts: false },
        );
        let q = "connection pool timeout";
        let target_text = "timeout retry budget hosts lorem ipsum dolor sit amet consectetur adipiscing elit";
        let target = db
            .insert_at("context", json!({ "summary": target_text }), now)
            .unwrap();
        for i in 0..200 {
            db.insert_at(
                "notes",
                json!({ "summary": format!("connection alpha{i} beta{i} gamma{i} delta{i} eps{i}") }),
                now - Duration::days(1000),
            )
            .unwrap();
        }
        let best = db
            .insert_at("decisions", json!({"summary": q}), now - Duration::days(1000))
            .unwrap();
        db.relate(&best.id, "relates_to", &target.id, None).unwrap();
        let mut fillers = Vec::new();
        let mut k = 0u64;
        while fillers.len() < 2100 {
            k += 1;
            let text = format!("lunch order friday table{k}");
            if hash_cos(q, &text) == 0.0 {
                fillers.push((json!({ "summary": text }), now - Duration::days(500)));
            }
        }
        let recs = db.insert_batch_at("notes", fillers).unwrap();
        for r in &recs {
            db.relate(&best.id, "relates_to", &r.id, None).unwrap();
        }
        println!(
            "{}",
            json!({"scenario": "H-setup", "target_cos": hash_cos(q, target_text),
                   "distractor_cos": hash_cos(q, "connection alpha1 beta1 gamma1 delta1 eps1"),
                   "hub_links": recs.len() + 1})
        );
        show_ex(&db, "H-hub-oldest-link", q, cfg(), 5);
        let mut no_qtc = cfg();
        no_qtc.qtc = None;
        show_ex(&db, "H-hub-oldest-link-noqtc", q, no_qtc, 5);
    }

    // E: edges through recall: an empty span, an open span, a linked
    // record deleted, a linked record with no vector.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.axil");
        let db = open(&path, ALL);
        let best = db
            .insert_at("decisions", json!({"summary": "connection pool timeout"}), now - Duration::days(3))
            .unwrap();
        let gone = db
            .insert_at("context", json!({"summary": "pool sizing notes"}), now - Duration::days(2))
            .unwrap();
        let short = db
            .insert_at("context", json!({"summary": "pool"}), now - Duration::days(1))
            .unwrap();
        db.relate(&best.id, "relates_to", &gone.id, None).unwrap();
        db.relate(&best.id, "relates_to", &short.id, None).unwrap();
        db.delete(&gone.id).unwrap();
        for q in [
            "connection pool timeout",
            "connection pool timeout in March 2020",
            "connection pool timeout since 2026-01-01",
            "connection pool timeout between 2026-04-09 and 2026-04-08",
            "connection pool timeout after 2027-01-01",
        ] {
            show_ex(&db, "E-edges", q, cfg(), 5);
        }
    }

    // Common word: fresh unrelated notes in the span share one common
    // query word ("fix"), while full-text search fills its list with old
    // records that hold both words; the answer holds both and is 20 days
    // old. Without a full-text engine, vector search's hits are the ones
    // that hold words.
    for (label, engines) in [
        (
            "common-word-fts-ts",
            Engines {
                vector: false,
                fts: true,
                graph: false,
                ts: true,
            },
        ),
        (
            "common-word-vec-ts",
            Engines {
                vector: true,
                fts: false,
                graph: false,
                ts: true,
            },
        ),
        ("common-word-all", ALL),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir.path().join("common-word.axil"), engines);
        common_word_store(&db, now);
        show_ex(&db, label, "auth fix in the last 30 days", cfg(), 5);
    }
}

/// The common-word store: 300 old notes holding both query words, the
/// answer, and 60 fresh notes holding one.
fn common_word_store(db: &Axil, now: DateTime<Utc>) {
    let old: Vec<_> = (0..300)
        .map(|i| {
            (
                json!({"summary": format!("auth fix note {i} for the login service")}),
                now - Duration::days(100 + (i % 100) as i64),
            )
        })
        .collect();
    db.insert_batch_at("notes", old).unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "auth fix shipped"}),
        now - Duration::days(20),
    )
    .unwrap();
    let fresh: Vec<_> = (0..60)
        .map(|i| {
            (
                json!({"summary": format!("quick fix for the flaky test {i}")}),
                now - Duration::hours(i as i64 + 1),
            )
        })
        .collect();
    db.insert_batch_at("context", fresh).unwrap();
}

/// Direct checks of the index and storage calls recall's sources use, at
/// their edges.
#[cfg(feature = "edges")]
fn edges() {
    use axil_core::{Engine, TimeSeriesIndex, VectorIndex};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("edge.axil");
    // Time series.
    let ts = axil_timeseries::TimeSeriesEngine::open(&path).unwrap();
    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let mut recs = Vec::new();
    for d in 0..5 {
        let mut r = axil_core::Record::new("notes", json!({"summary": format!("r{d}")}));
        r.created_at = base + Duration::days(d);
        r.updated_at = r.created_at;
        ts.on_record_insert(&r).unwrap();
        recs.push(r);
    }
    let us = |i: usize| recs[i].created_at.timestamp_micros();
    let names = |v: Vec<RecordId>| -> Vec<usize> {
        v.iter().map(|id| recs.iter().position(|r| &r.id == id).unwrap()).collect()
    };
    let all = |_: &RecordId, _: Option<&str>| true;
    let mut out = serde_json::Map::new();
    out.insert("open_both".into(), json!(names(ts.newest_in_range(&all, i64::MIN, i64::MAX, 3).unwrap())));
    out.insert("inclusive_end".into(), json!(names(ts.newest_in_range(&all, us(1), us(3), 10).unwrap())));
    out.insert("end_minus_1".into(), json!(names(ts.newest_in_range(&all, us(1), us(3) - 1, 10).unwrap())));
    out.insert("empty_span".into(), json!(names(ts.newest_in_range(&all, us(3), us(2), 10).unwrap())));
    out.insert("limit0".into(), json!(names(ts.newest_in_range(&all, i64::MIN, i64::MAX, 0).unwrap())));
    ts.on_record_delete(&recs[4].id).unwrap();
    out.insert("after_delete_newest".into(), json!(names(ts.newest_in_range(&all, i64::MIN, i64::MAX, 2).unwrap())));
    out.insert("end_max_minus_1".into(), json!(names(ts.newest_in_range(&all, us(0), i64::MAX - 1, 10).unwrap())));
    let not_r1 = |id: &RecordId, _: Option<&str>| *id != recs[1].id;
    out.insert("keep_skips_r1".into(), json!(names(ts.newest_in_range(&not_r1, i64::MIN, i64::MAX, 2).unwrap())));
    // Vectors.
    let vi = VectorEngine::open(&path, 4).unwrap();
    let a = RecordId::new();
    let b = RecordId::new();
    let missing = RecordId::new();
    vi.add(a.clone(), &[1.0, 0.0, 0.0, 0.0]).unwrap();
    vi.add(b.clone(), &[-1.0, 0.0, 0.0, 0.0]).unwrap();
    let zero_add = vi.add(RecordId::new(), &[0.0, 0.0, 0.0, 0.0]).is_ok();
    let c = vi.cosines(&[a.clone(), b.clone(), missing.clone(), a.clone()], &[1.0, 0.0, 0.0, 0.0]).unwrap();
    out.insert("cosines".into(), json!(format!("{c:?}")));
    let cz = vi.cosines(&[a.clone()], &[0.0, 0.0, 0.0, 0.0]).unwrap();
    out.insert("cosines_zero_query".into(), json!(format!("{cz:?}")));
    let cd = vi.cosines(&[a.clone()], &[1.0, 0.0]).unwrap();
    out.insert("cosines_dim_mismatch".into(), json!(format!("{cd:?}")));
    vi.on_record_delete(&a).unwrap();
    let cdel = vi.cosines(&[a.clone(), b.clone()], &[1.0, 0.0, 0.0, 0.0]).unwrap();
    out.insert("cosines_after_delete".into(), json!(format!("{cdel:?}")));
    out.insert("zero_vector_add_ok".into(), json!(zero_add));
    // Storage.
    let dir2 = tempfile::tempdir().unwrap();
    let db = Axil::open(dir2.path().join("s.axil")).build().unwrap();
    let r1 = db.insert("notes", json!({"summary": "one"})).unwrap();
    let r2 = db.insert("notes", json!({"summary": "two"})).unwrap();
    db.delete(&r2.id).unwrap();
    let got = db
        .storage()
        .get_many(&[r2.id.clone(), r1.id.clone(), RecordId::new(), r1.id.clone()])
        .unwrap();
    out.insert(
        "get_many".into(),
        json!(got.iter().map(|r| r.as_ref().map(|r| r.data["summary"].clone())).collect::<Vec<_>>()),
    );
    out.insert("get_many_empty".into(), json!(db.storage().get_many(&[]).unwrap().len()));
    println!("{}", serde_json::Value::Object(out));
}

/// Real bge-small embeddings: cosines of unrelated text, and the
/// evidence rule with vectors on.
#[cfg(feature = "bge")]
fn bge() {
    use axil_vector::models::EmbeddingModel;
    use axil_vector::AxilBuilderVectorExt;
    let open_bge = |path: &std::path::Path, graph: bool, ts: bool, fts: bool| -> Axil {
        let mut b = Axil::open(path).with_embedder_model(EmbeddingModel::BgeSmall).unwrap();
        if fts {
            b = b.with_fts_engine().unwrap();
        }
        if graph {
            b = b.with_graph_engine().unwrap();
        }
        if ts {
            b = b.with_timeseries_engine().unwrap();
        }
        b.build().unwrap()
    };
    let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
    let cfg = || cli_cfg(now);

    // 1. Cosines between a query and unrelated texts.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = open_bge(&dir.path().join("cos.axil"), false, false, false);
        let texts = [
            "friday lunch order",
            "quarterly budget offsite agenda",
            "the cat sat on the mat",
            "standup notes about the offsite",
            "renew the parking permit before june",
            "birthday cake for the team",
            "zzzz qqqq xxxx",
            "connection pool timeout raised to 30s",
        ];
        for t in texts {
            db.insert("notes", json!({ "summary": t })).unwrap();
        }
        let mut c = cli_cfg(now);
        c.dedup.enabled = false;
        c.dedup.completeness_widen = false;
        c.qtc = None;
        let r = db.recall("connection pool timeout", 20, Some(c)).unwrap();
        let rows: Vec<String> = r
            .iter()
            .map(|x| {
                let sim = x.explanation.signals.iter().find(|(n, _)| n == "vector_similarity").map_or(-1.0, |(_, v)| *v);
                format!("{sim:.3} {}", x.record.data["summary"].as_str().unwrap())
            })
            .collect();
        println!("{}", json!({"scenario": "bge-cosines", "query": "connection pool timeout", "rows": rows}));
    }

    // 2. Vector mode, a store larger than the pool: a fresh unrelated record
    // linked to the best hit; the relevant records are old.
    let topics = [
        "database connection settings for the api service",
        "pool size tuning for postgres connections",
        "timeout errors when the upstream is slow",
        "connection reset by peer under load",
        "http client keepalive and connection reuse",
        "thread pool exhaustion in the worker",
        "socket timeout on the payments gateway",
        "retry policy for transient connection failures",
    ];
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.axil");
        let db = open_bge(&path, true, true, true);
        let mut rng = Lcg(3);
        let mut items = Vec::new();
        for i in 0..400 {
            let t = topics[i % topics.len()];
            let w1 = rng.pick(FILLER);
            let w2 = rng.pick(FILLER);
            items.push((json!({"summary": format!("{t} {w1} {w2} case {i}")}), now - Duration::days(200 + (i as i64 % 50))));
        }
        db.insert_batch_at("notes", items).unwrap();
        let best = db
            .insert_at("decisions", json!({"summary": "connection pool timeout raised to 30s"}), now - Duration::days(90))
            .unwrap();
        let lunch = db
            .insert_at("context", json!({"summary": "friday lunch order"}), now - Duration::hours(1))
            .unwrap();
        show_ex(&db, "bge-V-unlinked", "connection pool timeout", cfg(), 5);
        db.relate(&best.id, "relates_to", &lunch.id, None).unwrap();
        show_ex(&db, "bge-V-linked", "connection pool timeout", cfg(), 5);
        // 3. The same store, a span query: unrelated notes from the last
        // two days, the answer 20 days old.
        db.insert_at("decisions", json!({"summary": "raised the connection pool timeout for the batch jobs"}), now - Duration::days(20))
            .unwrap();
        let notes: Vec<_> = (0..50)
            .map(|i| (json!({"summary": format!("standup notes {i} about the offsite")}), now - Duration::hours(i + 1)))
            .collect();
        db.insert_batch_at("notes", notes).unwrap();
        show_ex(&db, "bge-W-span", "connection pool timeout in the last 30 days", cfg(), 5);
    }
    // 4. Window, vector mode: the in-span answer is a paraphrase (a lower
    // cosine) and 25 days old; unrelated notes from the last two days.
    let only_weak = std::env::var("WEAK").is_ok();
    let paraphrases: &[&str] = if only_weak {
        &[
            "after the incident we gave the database more connections",
            "the api kept hanging, so we let requests wait longer for a free slot",
            "increased max idle conns in the service config",
        ]
    } else {
        &[
            "we bumped the db pool limit after the outage",
            "raised the connection pool timeout for the batch jobs",
        ]
    };
    for paraphrase in paraphrases.iter().copied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w2.axil");
        let db = open_bge(&path, true, true, true);
        let mut rng = Lcg(5);
        let mut items = Vec::new();
        for i in 0..400 {
            let t = topics[i % topics.len()];
            let w1 = rng.pick(FILLER);
            let w2 = rng.pick(FILLER);
            items.push((json!({"summary": format!("{t} {w1} {w2} case {i}")}), now - Duration::days(200 + (i as i64 % 50))));
        }
        db.insert_batch_at("notes", items).unwrap();
        db.insert_at("decisions", json!({"summary": paraphrase}), now - Duration::days(25))
            .unwrap();
        let notes: Vec<_> = [
            "friday lunch order",
            "renew the parking permit before june",
            "birthday cake for the team",
            "standup notes about the offsite",
            "book the meeting room for the retro",
            "update the onboarding doc links",
        ]
        .iter()
        .enumerate()
        .map(|(i, t)| (json!({"summary": *t}), now - Duration::hours(i as i64 + 1)))
        .collect();
        db.insert_batch_at("context", notes).unwrap();
        show_ex(&db, "bge-W2-paraphrase-unspanned", "connection pool timeout", cfg(), 5);
        show_ex(&db, "bge-W2-paraphrase-span", "connection pool timeout in the last 30 days", cfg(), 5);
    }
    // 5. The common-word store under bge-small, every engine on, and with
    // vectors and time only.
    if !only_weak {
        for (label, fts_and_graph) in [
            ("bge-common-word-all", true),
            ("bge-common-word-vec-ts", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = open_bge(
                &dir.path().join("common-word.axil"),
                fts_and_graph,
                true,
                fts_and_graph,
            );
            common_word_store(&db, now);
            show_ex(&db, label, "auth fix in the last 30 days", cfg(), 5);
        }
    }
    // 6. The span and link stores of `spans` under bge-small.
    if !only_weak {
        for (name, store, query) in SPAN_STORES {
            for (suffix, fts_and_graph) in [("all", true), ("vec-ts", false)] {
                let dir = tempfile::tempdir().unwrap();
                let db = open_bge(
                    &dir.path().join("span.axil"),
                    fts_and_graph,
                    true,
                    fts_and_graph,
                );
                let mut c = cfg();
                store(&db, now, &mut c);
                show_ex(&db, &format!("bge-{name}-{suffix}"), query, c, 5);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let db = open_bge(&dir.path().join("link.axil"), true, false, true);
        hub_link_store(&db, now);
        let mut c = cfg();
        c.qtc = None;
        show_ex(
            &db,
            "bge-hub-link-two-of-three-all",
            "connection pool timeout",
            c,
            5,
        );
    }
    // 7. The ranked span stores and the hub stores of `spans` under
    // bge-small.
    if !only_weak {
        for (name, store, query, answer, noise) in RANKED_SPAN_STORES {
            for (suffix, fts_and_graph) in [("all", true), ("vec-ts", false)] {
                let dir = tempfile::tempdir().unwrap();
                let db = open_bge(
                    &dir.path().join("span.axil"),
                    fts_and_graph,
                    true,
                    fts_and_graph,
                );
                let mut c = cfg();
                store(&db, now, &mut c);
                show_answer(
                    &db,
                    &format!("bge-{name}-{suffix}"),
                    query,
                    c,
                    answer,
                    noise,
                );
            }
        }
        for (name, store) in HUB_STORES {
            let dir = tempfile::tempdir().unwrap();
            let db = open_bge(&dir.path().join("hub.axil"), true, false, true);
            store(&db, now);
            let mut c = cfg();
            c.qtc = None;
            show_answer(
                &db,
                &format!("bge-{name}-all"),
                "auth fix",
                c,
                "auth fix shipped",
                "quick fix",
            );
        }
    }
}

type SpanStore = fn(&Axil, DateTime<Utc>, &mut RecallConfig);

/// The stores of the span scenarios, each with its query: what a record
/// the span reached is measured against before it joins.
const SPAN_STORES: [(&str, SpanStore, &str); 4] = [
    (
        "rare-and-common-word",
        rare_and_common_store,
        "auth fix in the last 30 days",
    ),
    (
        "filtered-out-hit",
        filtered_out_hit_store,
        "auth fix in the last 30 days",
    ),
    (
        "weak-hit-in-span",
        weak_hit_store,
        "auth fix in the last 30 days",
    ),
    (
        "read-cap",
        read_cap_store,
        "pool timeout in the last 30 days",
    ),
];

/// Fewer old records hold both "auth" and "fix" (50) than full-text search
/// lists, so its list fills with records holding one: 150 old "auth" only,
/// 400 old "fix" only. The answer holds both and is 20 days old; 60 fresh
/// notes hold "fix".
fn rare_and_common_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    let mut v = Vec::new();
    for i in 0..50 {
        v.push((
            json!({"summary": format!("auth fix note {i} for the login service")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    for i in 0..150 {
        v.push((
            json!({"summary": format!("auth service login flow note {i}")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    for i in 0..400 {
        v.push((
            json!({"summary": format!("fix the flaky build step {i}")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    db.insert_batch_at("notes", v).unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "auth fix shipped"}),
        now - Duration::days(20),
    )
    .unwrap();
    fresh_fix_notes(db, now);
}

/// The common-word store and one short "auth" record scoped global, which
/// the project-scoped recall asked here drops.
fn filtered_out_hit_store(db: &Axil, now: DateTime<Utc>, cfg: &mut RecallConfig) {
    common_word_store(db, now);
    db.insert_at(
        "notes",
        json!({"summary": "auth", "_scope": "global"}),
        now - Duration::days(100),
    )
    .unwrap();
    cfg.scope_filter = vec!["project".to_string()];
}

/// Inside the span the searches find the answer (both words) and one fresh
/// record holding "auth" alone; 60 fresh notes hold "fix". Old: 100 notes
/// holding both, 20 "auth" only, 300 short "fix" only (full-text search's
/// list ends among those, not among the fresh notes). The span bar taken
/// from the weakest hit inside is one keyword here, from the strongest two.
fn weak_hit_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    let mut v = Vec::new();
    for i in 0..100 {
        v.push((
            json!({"summary": format!("auth fix note {i} for the login service")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    for i in 0..20 {
        v.push((
            json!({"summary": format!("auth login {i}")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    for i in 0..300 {
        v.push((
            json!({"summary": format!("fix build {i}")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    db.insert_batch_at("notes", v).unwrap();
    db.insert_at(
        "notes",
        json!({"summary": "auth"}),
        now - Duration::hours(2),
    )
    .unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "auth fix shipped"}),
        now - Duration::days(20),
    )
    .unwrap();
    fresh_fix_notes(db, now);
}

/// A long in-span answer holding both words behind 400 closer in-span
/// records holding "pool" only: recall reads four records per place it
/// wants, closest by their own vector first, so the answer is not read.
fn read_cap_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    let old: Vec<_> = (0..200)
        .map(|i| {
            (
                json!({"summary": format!("pool timeout case {i}")}),
                now - Duration::days(60 + (i % 140) as i64),
            )
        })
        .collect();
    db.insert_batch_at("notes", old).unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "pool timeout"}),
        now - Duration::days(2),
    )
    .unwrap();
    let notes: Vec<_> = (0..400)
        .map(|i| {
            (
                json!({"summary": format!("pool note {i}")}),
                now - Duration::hours(1 + (i % 400) as i64),
            )
        })
        .collect();
    db.insert_batch_at("context", notes).unwrap();
    let words: Vec<String> = (0..40).map(|k| format!("w{k}x")).collect();
    let answer = format!("we raised the pool timeout {}", words.join(" "));
    db.insert_at(
        "decisions",
        json!({"summary": answer}),
        now - Duration::days(10),
    )
    .unwrap();
}

/// Sixty fresh notes in the last 60 hours, each holding "fix" only.
fn fresh_fix_notes(db: &Axil, now: DateTime<Utc>) {
    let fresh: Vec<_> = (0..60)
        .map(|i| {
            (
                json!({"summary": format!("quick fix for the flaky test {i}")}),
                now - Duration::hours(i as i64 + 1),
            )
        })
        .collect();
    db.insert_batch_at("context", fresh).unwrap();
}

/// 200 old hits holding all three words of "connection pool timeout", the
/// best hit, and a fresh record linked to it holding two ("pool timeout").
fn hub_link_store(db: &Axil, now: DateTime<Utc>) {
    let hits: Vec<_> = (0..200)
        .map(|i| {
            let filler: Vec<String> = (0..20).map(|k| format!("f{i}y{k}")).collect();
            (
                json!({"summary": format!("connection pool timeout {}", filler.join(" "))}),
                now - Duration::days(1000),
            )
        })
        .collect();
    db.insert_batch_at("notes", hits).unwrap();
    let best = db
        .insert_at(
            "decisions",
            json!({"summary": "connection pool timeout"}),
            now - Duration::days(1000),
        )
        .unwrap();
    let linked = db
        .insert_at(
            "context",
            json!({"summary": "pool timeout retry budget hosts lorem ipsum dolor sit amet consectetur adipiscing elit"}),
            now,
        )
        .unwrap();
    db.relate(&best.id, "relates_to", &linked.id, None).unwrap();
}

/// The top 20 for `q`: where the first result starting with `answer` ranks
/// and how it came in, how many results starting with `noise` are in the
/// top 5 and the top 20, how many joined through the span and through a
/// link, and the top 5.
fn show_answer(db: &Axil, label: &str, q: &str, cfg: RecallConfig, answer: &str, noise: &str) {
    let r = db.recall(q, 20, Some(cfg)).unwrap();
    let text =
        |x: &axil_core::RecallResult| x.record.data["summary"].as_str().unwrap_or("?").to_string();
    #[cfg(feature = "joined")]
    let via = |x: &axil_core::RecallResult| {
        x.explanation
            .joined_via
            .clone()
            .unwrap_or_else(|| "search".into())
    };
    #[cfg(not(feature = "joined"))]
    let via = |_: &axil_core::RecallResult| String::from("-");
    let at = r.iter().position(|x| text(x).starts_with(answer));
    let noise_in = |n: usize| {
        r.iter()
            .take(n)
            .filter(|x| text(x).starts_with(noise))
            .count()
    };
    let joined = |how: &str| r.iter().filter(|x| via(x) == how).count();
    let top5: Vec<String> = r
        .iter()
        .take(5)
        .map(|x| {
            let s = text(x);
            format!("{:.3} [{}] {}", x.score, via(x), &s[..s.len().min(44)])
        })
        .collect();
    println!(
        "{}",
        json!({"scenario": label, "query": q, "answer_rank": at.map(|p| p + 1),
               "answer_via": at.map(|p| via(&r[p])), "noise_top5": noise_in(5),
               "noise_top20": noise_in(20), "window_in_20": joined("window"),
               "graph_in_20": joined("graph"), "top5": top5})
    );
}

/// A span store, its query, the text the answer starts with and the text
/// the noise starts with.
type RankedSpanStore = (
    &'static str,
    SpanStore,
    &'static str,
    &'static str,
    &'static str,
);

/// Span stores ranked in the top 20 (see [`show_answer`]).
const RANKED_SPAN_STORES: [RankedSpanStore; 5] = [
    (
        "only-weak-hit-inside",
        only_weak_hit_store,
        "auth fix in the last 30 days",
        "we shipped",
        "quick fix",
    ),
    (
        "two-of-three-beyond-reach",
        two_of_three_store,
        "connection pool timeout in the last 30 days",
        "raised the pool",
        "connection reset",
    ),
    (
        "two-of-three-beyond-reach-weak-hit-inside",
        two_of_three_weak_store,
        "connection pool timeout in the last 30 days",
        "raised the pool",
        "connection reset",
    ),
    (
        "keywordless-span",
        keywordless_store,
        "what did we do in the last 7 days",
        "thisweek",
        "we did",
    ),
    (
        "one-keyword-no-hit-holds",
        keywordless_store,
        "what happened in the last 7 days",
        "thisweek",
        "we did",
    ),
];

/// 300 old notes holding both "auth" and "fix", 100 to 199 days old.
fn old_both_notes(db: &Axil, now: DateTime<Utc>) {
    let old: Vec<_> = (0..300)
        .map(|i| {
            (
                json!({"summary": format!("auth fix note {i} for the login service")}),
                now - Duration::days(100 + (i % 100) as i64),
            )
        })
        .collect();
    db.insert_batch_at("notes", old).unwrap();
}

/// Sixty fresh notes in the last 60 hours, each holding "fix" only, stored
/// one at a time; their ids.
fn fresh_fix_ids(db: &Axil, now: DateTime<Utc>) -> Vec<RecordId> {
    (0..60)
        .map(|i| {
            db.insert_at(
                "context",
                json!({"summary": format!("quick fix for the flaky test {i}")}),
                now - Duration::hours(i as i64 + 1),
            )
            .unwrap()
            .id
        })
        .collect()
}

/// The only search hit inside the span is a short fresh note holding
/// "auth" alone. The answer holds both words but is long, so neither search
/// reaches it; the 300 hits outside the span hold both; 60 fresh notes hold
/// "fix".
fn only_weak_hit_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    old_both_notes(db, now);
    let filler: Vec<String> = (0..40).map(|k| format!("w{k}x")).collect();
    db.insert_at(
        "decisions",
        json!({"summary": format!("we shipped the auth fix {}", filler.join(" "))}),
        now - Duration::days(20),
    )
    .unwrap();
    db.insert_at(
        "notes",
        json!({"summary": "auth"}),
        now - Duration::hours(2),
    )
    .unwrap();
    fresh_fix_ids(db, now);
}

/// Inside the span: the hit "connection pool timeout" and, long enough
/// that neither search reaches it, an answer holding two of the three
/// words. Outside: 100 old records holding all three, 100 holding two.
fn two_of_three_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    two_of_three(db, now, false);
}

/// The two-of-three store with a weak hit inside the span as well: a fresh
/// "timeout" the searches reach, and 40 fresh records holding
/// "connection" only (57 old records hold two words, 12 one).
fn two_of_three_weak_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    two_of_three(db, now, true);
}

fn two_of_three(db: &Axil, now: DateTime<Utc>, weak_inside: bool) {
    let mut v = Vec::new();
    for i in 0..100 {
        v.push((
            json!({"summary": format!("connection pool timeout case {i}")}),
            now - Duration::days(60 + (i % 100) as i64),
        ));
    }
    for i in 0..if weak_inside { 57 } else { 100 } {
        v.push((
            json!({"summary": format!("pool timeout {i}")}),
            now - Duration::days(60 + (i % 100) as i64),
        ));
    }
    if weak_inside {
        for i in 0..12 {
            v.push((
                json!({"summary": format!("pool sizing {i}")}),
                now - Duration::days(60 + (i % 100) as i64),
            ));
        }
    }
    db.insert_batch_at("notes", v).unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "connection pool timeout"}),
        now - Duration::days(3),
    )
    .unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "raised the pool timeout for the billing service after the incident review on the shared cluster nodes"}),
        now - Duration::days(10),
    )
    .unwrap();
    if weak_inside {
        db.insert_at(
            "notes",
            json!({"summary": "timeout"}),
            now - Duration::days(1),
        )
        .unwrap();
        let noise: Vec<_> = (0..40)
            .map(|i| {
                (
                    json!({"summary": format!("connection reset seen by probe {i}")}),
                    now - Duration::hours(i as i64 + 1),
                )
            })
            .collect();
        db.insert_batch_at("context", noise).unwrap();
    }
}

/// 300 old notes "we did the billing deploy N"; in the last 7 days, 30
/// "thisweek item N on the search indexer" and 5 "we did reindex N".
fn keywordless_store(db: &Axil, now: DateTime<Utc>, _: &mut RecallConfig) {
    let old: Vec<_> = (0..300)
        .map(|i| {
            (
                json!({"summary": format!("we did the billing deploy {i}")}),
                now - Duration::days(30 + (i % 100) as i64),
            )
        })
        .collect();
    db.insert_batch_at("notes", old).unwrap();
    let week: Vec<_> = (0..30)
        .map(|i| {
            (
                json!({"summary": format!("thisweek item {i} on the search indexer")}),
                now - Duration::hours(3 + 5 * i as i64),
            )
        })
        .collect();
    db.insert_batch_at("context", week).unwrap();
    let reached: Vec<_> = (0..5)
        .map(|i| {
            (
                json!({"summary": format!("we did reindex {i}")}),
                now - Duration::hours(4 + 7 * i as i64),
            )
        })
        .collect();
    db.insert_batch_at("context", reached).unwrap();
}

/// A link store and the hub's text: the answer "auth fix shipped" (20 days
/// old) and a hub hit (30 days old) linked to 60 fresh notes holding "fix"
/// alone, for "auth fix".
type HubStore = (&'static str, fn(&Axil, DateTime<Utc>));

const HUB_STORES: [HubStore; 2] = [
    ("hub-common-word", hub_common_word_store),
    (
        "hub-holding-only-the-common-word",
        hub_only_common_word_store,
    ),
];

/// 300 old notes holding both words, the answer, and the hub "auth fix
/// session", which holds both.
fn hub_common_word_store(db: &Axil, now: DateTime<Utc>) {
    old_both_notes(db, now);
    hub_with_fresh_links(db, now, "auth fix session");
}

/// 300 old notes holding "fix" alone, two holding both words, the answer,
/// and the hub "fix session", which holds "fix" alone. Few records hold
/// "auth", so the hub is among the strongest hits: a seed holding only the
/// common query word, whose fresh links hold as many words as it does.
fn hub_only_common_word_store(db: &Axil, now: DateTime<Utc>) {
    let mut v = Vec::new();
    for i in 0..300 {
        v.push((
            json!({"summary": format!("fix build {i}")}),
            now - Duration::days(100 + (i % 100) as i64),
        ));
    }
    for i in 0..2 {
        v.push((
            json!({"summary": format!("auth fix note {i} for the login service")}),
            now - Duration::days(100),
        ));
    }
    db.insert_batch_at("notes", v).unwrap();
    hub_with_fresh_links(db, now, "fix session");
}

fn hub_with_fresh_links(db: &Axil, now: DateTime<Utc>, hub: &str) {
    db.insert_at(
        "decisions",
        json!({"summary": "auth fix shipped"}),
        now - Duration::days(20),
    )
    .unwrap();
    let hub = db
        .insert_at(
            "sessions",
            json!({"summary": hub}),
            now - Duration::days(30),
        )
        .unwrap();
    for id in fresh_fix_ids(db, now) {
        db.relate(&hub.id, "touched", &id, None).unwrap();
    }
}

/// What a record a span or a link reached is measured against: the span
/// stores with full-text search and time, vectors and time, and every
/// engine; the link store with full-text search and the graph, vectors and
/// the graph, and every engine (query-time chunking off, as in H).
fn spans() {
    let now = bench_now();
    let fts_ts = Engines {
        vector: false,
        fts: true,
        graph: false,
        ts: true,
    };
    let vec_ts = Engines {
        vector: true,
        fts: false,
        graph: false,
        ts: true,
    };
    for (name, store, query) in SPAN_STORES {
        for (suffix, engines) in [("fts-ts", fts_ts), ("vec-ts", vec_ts), ("all", ALL)] {
            let dir = tempfile::tempdir().unwrap();
            let db = open(&dir.path().join("span.axil"), engines);
            let mut c = cli_cfg(now);
            store(&db, now, &mut c);
            show_ex(&db, &format!("{name}-{suffix}"), query, c, 5);
        }
    }
    let fts_graph = Engines {
        vector: false,
        fts: true,
        graph: true,
        ts: false,
    };
    let vec_graph = Engines {
        vector: true,
        fts: false,
        graph: true,
        ts: false,
    };
    for (suffix, engines) in [
        ("fts-graph", fts_graph),
        ("vec-graph", vec_graph),
        ("all", ALL),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir.path().join("link.axil"), engines);
        hub_link_store(&db, now);
        let mut c = cli_cfg(now);
        c.qtc = None;
        show_ex(
            &db,
            &format!("hub-link-two-of-three-{suffix}"),
            "connection pool timeout",
            c,
            5,
        );
    }
    for (name, store, query, answer, noise) in RANKED_SPAN_STORES {
        for (suffix, engines) in [("fts-ts", fts_ts), ("vec-ts", vec_ts), ("all", ALL)] {
            let dir = tempfile::tempdir().unwrap();
            let db = open(&dir.path().join("span.axil"), engines);
            let mut c = cli_cfg(now);
            store(&db, now, &mut c);
            show_answer(&db, &format!("{name}-{suffix}"), query, c, answer, noise);
        }
    }
    for (name, store) in HUB_STORES {
        for (suffix, engines) in [
            ("fts-graph", fts_graph),
            ("vec-graph", vec_graph),
            ("all", ALL),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = open(&dir.path().join("hub.axil"), engines);
            store(&db, now);
            let mut c = cli_cfg(now);
            c.qtc = None;
            show_answer(
                &db,
                &format!("{name}-{suffix}"),
                "auth fix",
                c,
                "auth fix shipped",
                "quick fix",
            );
        }
    }
}

fn weights_compat() {
    let old = r#"{"vector":0.4,"recency":0.15,"graph":0.15,"keyword":0.1,"feedback":0.05,"temporal":0.1,"preference":0.05,"activation":0.0,"importance":0.0,"rrf":0.0}"#;
    let parsed: Result<ScoreWeights, _> = serde_json::from_str(old);
    println!(
        "{}",
        json!({"scenario": "weights-with-rrf", "loads": parsed.is_ok(), "err": parsed.err().map(|e| e.to_string())})
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("scenarios") {
        weights_compat();
        #[cfg(feature = "sources")]
        mask_vs_absent();
    }
    match args.get(1).map(String::as_str) {
        Some("build") => build(std::path::Path::new(&args[2]), args[3].parse().unwrap()),
        Some("query") => query(
            std::path::Path::new(&args[2]),
            args[3].parse().unwrap(),
            &args[4],
        ),
        Some("scenarios") => scenarios(),
        Some("scenarios2") => scenarios2(),
        Some("spans") => spans(),
        #[cfg(feature = "edges")]
        Some("edges") => edges(),
        #[cfg(feature = "bge")]
        Some("bge") => bge(),
        _ => eprintln!("usage: build <dir> <n> | query <dir> <iters> <label> | scenarios | scenarios2 | spans | bge | edges"),
    }
}
