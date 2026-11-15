//! Recall's ranking must not depend on how many results were asked for, and
//! recency must not decide which candidates get the query-time-chunk blend.
//!
//! - `recall(q, k)` is a prefix of `recall(q, k')` for any `k < k'` up to the
//!   candidate pool. A pool that grew with `k` let graph proximity (links to
//!   the rest of the pool) lift well-connected records over the answer.
//! - The chunk blend goes to the most relevant candidates, ranked without
//!   recency. When the window followed the plain fused order, a relevant old
//!   record that recency pushed below it was never rescored.
//! - Code-index rows, which code-search embeds into the same vector index,
//!   take no place among recall's vector candidates.
//! - Equal scores come back in record-id order, the same in every process,
//!   from recall and from full-text search.
//! - Graph proximity counts only for a query that names an entity, and only
//!   for the candidates linked to it.
//! - A long record gets a vector per dialog turn or fact, and a database
//!   written with older pieces can be re-split.
//! - A query that names a span of time keeps the candidates inside it, and
//!   ranks on relevance alone when none are. A record's `event_time`, when
//!   it has one, says where in time it falls.
//! - The records linked to the strongest candidates are candidates too,
//!   scored like the rest, when the query has evidence for them: by its best
//!   stored vector a record is as close to the query as a vector hit, or a
//!   query keyword is a whole word of its text. A positive cosine is none:
//!   under a real embedding model nearly every text has one. Entity rows they
//!   link to never come back, nor take a share of the links looked at. A
//!   hub's links are looked at closest first, its oldest among thousands too.
//! - The records stored inside a named span are candidates when the searches
//!   found something inside it, with the same evidence, or when they found
//!   nothing at all, without it.
//! - Without a query vector (full-text search only), a linked or in-span
//!   record with no match never displaces a hit, nor one that holds a query
//!   keyword only inside a longer word ("db" in "feedback").
//! - Only search hits decide whether a span holds the answer: a record joined
//!   through a link does not make the span filter drop them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axil_core::scoring::QtcConfig;
use axil_core::{Axil, RecallConfig, ScoreWeights, TextEmbedder};
use axil_graph::GraphEngine;
use axil_vector::VectorEngine;
use chrono::{Duration, Utc};
use serde_json::json;

const DIMS: usize = 32;

/// Bag of words: a few words own a dimension each, every other word hashes
/// into the rest, so cosines follow word overlap and are easy to reason about.
fn bag(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; DIMS];
    for word in text.split_whitespace() {
        let w = word
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        let dim = match w.as_str() {
            "connection" => 0,
            "pool" => 1,
            "timeout" => 2,
            _ => 3 + w.bytes().map(usize::from).sum::<usize>() % (DIMS - 3),
        };
        v[dim] += 1.0;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

#[derive(Default)]
struct Bag {
    /// Texts embedded through `embed_batch`, which query-time chunking uses.
    batched_texts: AtomicUsize,
}

impl TextEmbedder for Bag {
    fn embed(&self, text: &str) -> axil_core::Result<Vec<f32>> {
        Ok(bag(text))
    }

    fn embed_batch(&self, texts: &[&str]) -> axil_core::Result<Vec<Vec<f32>>> {
        self.batched_texts.fetch_add(texts.len(), Ordering::Relaxed);
        Ok(texts.iter().map(|t| bag(t)).collect())
    }
}

fn open(path: &std::path::Path, embedder: Arc<Bag>, graph: bool) -> Axil {
    let mut builder = Axil::open(path)
        .with_vector_index(Box::new(VectorEngine::open(path, DIMS).unwrap()))
        .with_embedder(Box::new(SharedBag(embedder)));
    if graph {
        builder = builder.with_graph_index(Arc::new(GraphEngine::open(path).unwrap()));
    }
    builder.build().unwrap()
}

struct SharedBag(Arc<Bag>);

impl TextEmbedder for SharedBag {
    fn embed(&self, text: &str) -> axil_core::Result<Vec<f32>> {
        self.0.embed(text)
    }

    fn embed_batch(&self, texts: &[&str]) -> axil_core::Result<Vec<Vec<f32>>> {
        self.0.embed_batch(texts)
    }
}

/// The CLI's recall configuration: vector/recency split at the default alpha,
/// query-time chunks on.
fn cli_config() -> RecallConfig {
    RecallConfig {
        weights: ScoreWeights::with_vector_recency_split(0.7),
        qtc: Some(QtcConfig::default()),
        ..Default::default()
    }
}

fn ids(db: &Axil, query: &str, top_k: usize, cfg: RecallConfig) -> Vec<String> {
    db.recall(query, top_k, Some(cfg))
        .unwrap()
        .into_iter()
        .map(|r| r.record.id.to_string())
        .collect()
}

/// Deterministic pseudo-random stream so the corpus is the same every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

#[test]
fn a_smaller_top_k_returns_a_prefix_of_a_larger_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pool.axil");
    let db = open(&path, Arc::default(), true);

    const VOCAB: &[&str] = &[
        "connection", "pool", "timeout", "cache", "retry", "index", "vector", "graph", "hook",
        "daemon", "socket", "budget", "boot", "commit", "schema", "entity", "drain", "lock",
    ];
    let mut rng = Lcg(7);
    let mut records = Vec::new();
    let now = Utc::now();
    for i in 0..300 {
        let words: Vec<&str> = (0..6)
            .map(|_| VOCAB[rng.next() as usize % VOCAB.len()])
            .collect();
        let rec = db
            .insert_at(
                "notes",
                json!({ "summary": format!("{} note {i}", words.join(" ")) }),
                now - Duration::hours(rng.next() as i64 % 2000),
            )
            .unwrap();
        records.push(rec.id);
    }
    // A few hubs linked to many records, so graph proximity depends on which
    // records share the pool.
    for hub in 0..4 {
        for _ in 0..80 {
            let other = &records[rng.next() as usize % records.len()];
            if other != &records[hub] {
                db.relate(&records[hub], "relates_to", other, None).unwrap();
            }
        }
    }

    for query in [
        "connection pool timeout",
        "vector index budget",
        "daemon socket lock",
        "boot schema commit",
        "hook drain retry",
    ] {
        let k5 = ids(&db, query, 5, cli_config());
        let k10 = ids(&db, query, 10, cli_config());
        let k25 = ids(&db, query, 25, cli_config());
        let k40 = ids(&db, query, 40, cli_config());
        assert_eq!(k5, k10[..5], "{query}: top 5 of k=10 differs from k=5");
        assert_eq!(k10, k25[..10], "{query}: top 10 of k=25 differs from k=10");
        assert_eq!(k25, k40[..25], "{query}: top 25 of k=40 differs from k=25");
    }
}

#[test]
fn an_old_record_that_matches_best_is_not_stuck_below_a_rescoring_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("window.axil");
    let db = open(&path, Arc::default(), false);
    let now = Utc::now();

    // Cosine with the query ≈ 0.87, but 400 days old: the fused score, which
    // carries recency, ranks it below every recent record.
    let old = db
        .insert_at(
            "decisions",
            json!({"summary": "connection pool timeout retry"}),
            now - Duration::days(400),
        )
        .unwrap();
    // Cosine ≈ 0.67 and brand new: more of these than the old 20-record
    // rescoring window.
    for i in 0..30 {
        db.insert_at(
            "commits",
            json!({"summary": format!("connection pool cache{i}")}),
            now - Duration::minutes(i),
        )
        .unwrap();
    }

    let query = "connection pool timeout";
    let ranked = ids(&db, query, 5, cli_config());
    assert_eq!(
        ranked.first(),
        Some(&old.id.to_string()),
        "the best content match ranks first: {ranked:?}"
    );

    // With room for one record in the window, the blend goes to the most
    // relevant record, not to the newest one that leads the fused order.
    let narrow = RecallConfig {
        qtc: Some(QtcConfig {
            top_k: 1,
            ..QtcConfig::default()
        }),
        ..cli_config()
    };
    let results = db.recall(query, 5, Some(narrow)).unwrap();
    let blended: Vec<String> = results
        .iter()
        .filter(|r| r.explanation.signals.iter().any(|(n, _)| n == "qtc_best_chunk"))
        .map(|r| r.record.id.to_string())
        .collect();
    assert_eq!(blended, vec![old.id.to_string()]);
}

#[test]
fn only_the_window_is_embedded_at_query_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("budget.axil");
    // Insert with FTS only, so nothing gets a vector.
    {
        let db = Axil::open(&path)
            .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
            .build()
            .unwrap();
        for i in 0..12 {
            db.insert("notes", json!({"summary": format!("connection pool note {i}")}))
                .unwrap();
        }
    }

    let bag = Arc::new(Bag::default());
    let db = Axil::open(&path)
        .with_vector_index(Box::new(VectorEngine::open(&path, DIMS).unwrap()))
        .with_embedder(Box::new(SharedBag(bag.clone())))
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .build()
        .unwrap();

    let cfg = RecallConfig {
        qtc: Some(QtcConfig {
            top_k: 3,
            ..QtcConfig::default()
        }),
        ..cli_config()
    };
    let results = db.recall("connection pool", 10, Some(cfg)).unwrap();
    assert!(!results.is_empty(), "FTS still finds the records");
    // Each record is one short chunk, so three texts means three records.
    assert_eq!(
        bag.batched_texts.load(Ordering::Relaxed),
        3,
        "records with no stored chunk vectors are embedded only inside the window"
    );
}

#[test]
fn code_index_vectors_take_no_place_among_memory_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("code.axil");
    let db = open(&path, Arc::default(), false);

    let memory = db
        .insert(
            "decisions",
            json!({"summary": "raise the connection pool timeout for slow hosts"}),
        )
        .unwrap();
    // More code proxies than recall's vector candidates, every one a closer
    // match than the memory, embedded the way the indexer embeds them.
    for i in 0..200 {
        let text = format!("connection pool timeout f{i}");
        let proxy = db
            .insert(
                "_idx_code_proxies",
                json!({"proxy_text": text, "path": format!("src/f{i}.rs")}),
            )
            .unwrap();
        db.embed_text(&proxy.id, &text).unwrap();
    }

    let results = db
        .recall("connection pool timeout", 5, Some(cli_config()))
        .unwrap();
    let tables: Vec<&str> = results.iter().map(|r| r.record.table.as_str()).collect();
    assert!(
        !tables.iter().any(|t| t.starts_with("_idx_")),
        "code-index rows are not memory recall results: {tables:?}"
    );
    assert_eq!(
        results.first().map(|r| &r.record.id),
        Some(&memory.id),
        "the memory is found past the code rows"
    );
    // Code-search reads the same vectors through `similar_to`, unchanged.
    let similar = db.similar_to("connection pool timeout", 5).unwrap();
    assert!(similar.iter().all(|(r, _)| r.table == "_idx_code_proxies"));
}

#[test]
fn equal_scores_come_back_in_record_id_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ties.axil");
    let db = Axil::open(&path)
        .with_vector_index(Box::new(VectorEngine::open(&path, DIMS).unwrap()))
        .with_embedder(Box::new(SharedBag(Arc::default())))
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .build()
        .unwrap();

    // The same text at the same time, each in a table of its own so none
    // supersedes another: every signal scores them alike.
    let at = Utc::now() - Duration::days(1);
    let mut expected: Vec<String> = (0..12)
        .map(|i| {
            db.insert_at(
                &format!("notes{i}"),
                json!({"summary": "connection pool timeout"}),
                at,
            )
            .unwrap()
            .id
            .to_string()
        })
        .collect();
    // Re-index half of them, so the full-text index holds them after the
    // others and its own tie order is no longer the id order.
    for id in &expected[..6] {
        let id = axil_core::RecordId::from_string(id).unwrap();
        let record = db.get(&id).unwrap().unwrap();
        db.update(&id, record.data).unwrap();
    }
    // Full-text search breaks ties by id, oldest first; recall newest first,
    // the way its recency term leans.
    expected.sort();
    let newest_first: Vec<String> = expected.iter().rev().cloned().collect();

    // Recall gathers candidates in hash maps, whose order changes with every
    // map, so twenty runs would show any tie left to that order. Without the
    // query-time chunk rerank: it embeds each chunk under a header naming the
    // record's table, so records in different tables no longer tie there.
    let query = "connection pool timeout";
    let no_qtc = || RecallConfig {
        qtc: None,
        ..cli_config()
    };
    for _ in 0..20 {
        assert_eq!(ids(&db, query, 12, no_qtc()), newest_first, "recall");
        let fts: Vec<String> = db
            .search_text(query, 12)
            .unwrap()
            .into_iter()
            .map(|(r, _)| r.id.to_string())
            .collect();
        assert_eq!(fts, expected, "full-text search");
    }
    drop(db);

    // Without vectors, recall's candidates come in the full-text index's
    // order alone.
    let db = Axil::open(&path)
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .build()
        .unwrap();
    for _ in 0..20 {
        assert_eq!(
            ids(&db, query, 12, no_qtc()),
            newest_first,
            "recall over full-text search only"
        );
    }
}

#[test]
fn a_named_span_keeps_the_candidates_inside_it() {
    use chrono::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("span.axil");
    let db = open(&path, Arc::default(), false);
    let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
    let march = db
        .insert_at(
            "decisions",
            json!({"summary": "raise the connection pool timeout"}),
            Utc.with_ymd_and_hms(2026, 3, 12, 9, 0, 0).unwrap(),
        )
        .unwrap();
    let april = db
        .insert_at(
            "commits",
            json!({"summary": "connection pool timeout"}),
            now - Duration::days(1),
        )
        .unwrap();
    let cfg = RecallConfig {
        now,
        ..cli_config()
    };

    let unscoped = ids(&db, "connection pool timeout", 5, cfg.clone());
    assert_eq!(unscoped.first(), Some(&april.id.to_string()));
    assert_eq!(
        ids(&db, "connection pool timeout in March", 5, cfg.clone()),
        vec![march.id.to_string()]
    );
    // Nothing falls in January: the span is set aside.
    assert_eq!(
        ids(&db, "connection pool timeout in January", 5, cfg).len(),
        2
    );
}

#[test]
fn a_record_falls_in_time_where_its_event_time_says() {
    use chrono::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("event.axil");
    let db = open(&path, Arc::default(), false);
    let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
    // Written yesterday, about a release in March.
    let release = db
        .insert_at(
            "context",
            json!({"summary": "the connection pool release", "event_time": "2026-03-12"}),
            now - Duration::days(1),
        )
        .unwrap();
    // Written in March about something that happened then too.
    let march = db
        .insert_at(
            "decisions",
            json!({"summary": "raise the connection pool timeout"}),
            Utc.with_ymd_and_hms(2026, 3, 20, 9, 0, 0).unwrap(),
        )
        .unwrap();
    // Written in April, no event_time.
    db.insert_at(
        "commits",
        json!({"summary": "connection pool release"}),
        now - Duration::days(2),
    )
    .unwrap();
    let cfg = RecallConfig {
        now,
        ..cli_config()
    };

    let mut in_march = ids(&db, "connection pool release in March", 5, cfg);
    in_march.sort();
    let mut expected = vec![release.id.to_string(), march.id.to_string()];
    expected.sort();
    assert_eq!(in_march, expected);
}

#[test]
fn graph_proximity_needs_an_entity_the_query_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.axil");
    let db = open(&path, Arc::default(), true);
    let now = Utc::now();
    let mut named = Vec::new();
    for i in 0..3 {
        let summary = format!("AuthService connection pool timeout {i}");
        let rec = db
            .insert_at("notes", json!({ "summary": summary }), now - Duration::hours(i))
            .unwrap();
        named.push(rec.id);
    }
    let mut all = named.clone();
    for i in 0..5 {
        let summary = format!("connection pool timeout plain{i}");
        let rec = db
            .insert_at("notes", json!({ "summary": summary }), now - Duration::hours(i))
            .unwrap();
        all.push(rec.id);
    }
    // Every record linked to every other: there are links to count.
    for a in &all {
        for b in &all {
            if a < b {
                db.relate(a, "relates_to", b, None).unwrap();
            }
        }
    }

    let lifted = |query: &str| -> Vec<String> {
        let mut ids: Vec<String> = db
            .recall(query, 8, Some(cli_config()))
            .unwrap()
            .into_iter()
            .filter(|r| {
                r.explanation
                    .signals
                    .iter()
                    .any(|(name, value)| name == "graph_proximity" && *value > 0.0)
            })
            .map(|r| r.record.id.to_string())
            .collect();
        ids.sort();
        ids
    };
    // No entity named: no graph signal, however linked the records are.
    assert_eq!(lifted("connection pool timeout"), Vec::<String>::new());
    // Naming one: the records linked to it, and only those.
    let mut expected: Vec<String> = named.iter().map(ToString::to_string).collect();
    expected.sort();
    assert_eq!(lifted("AuthService connection pool timeout"), expected);
}

/// Shares one word ("pool") with "connection pool timeout" among many, so its
/// cosine to the query is positive but below every record that shares one
/// word in six: vector search does not reach it past 200 of those. One word
/// is evidence enough for a link from a search hit holding one, not from one
/// holding all three, nor for a span whose hit holds all three.
const FAINT_MATCH: &str = "the retry budget for hosts behind the shared pool of slow \
                           workers in staging east west north south region";

/// Holds two words of "connection pool timeout" ("pool", "timeout") among
/// 28, so its cosine to the query is below every record that shares one word
/// in six, under the bag of words and the realistic embedder both: vector
/// search does not reach it past 200 of those. Two words are more than half
/// of the three a search hit holding all of them holds, so they are evidence
/// for a link from it.
const FAINT_TWO_WORDS: &str = "the retry budget for hosts behind the shared pool of slow \
                               workers in staging east west north south region after the \
                               long timeout on the billing ledger replicas";

/// Shares no word with "connection pool timeout": its cosine to the query is
/// 0 and it holds none of the query's keywords.
const NO_MATCH: &str = "friday lunch order";

/// Holds every word of "connection pool timeout" among some sixty, so its
/// cosine to the query is below [`FAINT_MATCH`]'s: vector search does not
/// reach it, and the words it holds are the evidence.
const EVERY_WORD_LONG: &str = "the connection pool timeout we traced to the retry budget \
                               for hosts behind the shared workers in staging east west \
                               north south region during the quarterly load test that the \
                               platform team ran against the billing ledger replicas while \
                               the cache warmers were paused and the deploy freeze held for \
                               every service in the cluster except the search indexers and \
                               nightly export jobs";

/// A store where vector search cannot reach `target`: 200 old records share
/// one word with the query, filling the vector candidates, and `target`
/// holds two of its three words among many. It is new, so it outscores them
/// once it is a candidate. `best` matches the query outright; `unmatched`
/// matches nothing and is newest of all. Returns `(best, target, unmatched)`.
fn out_of_reach(db: &Axil) -> [axil_core::RecordId; 3] {
    let now = Utc::now();
    for i in 0..200 {
        db.insert_at(
            "notes",
            json!({ "summary": format!("connection alpha{i} beta{i} gamma{i} delta{i} eps{i}") }),
            now - Duration::days(1000),
        )
        .unwrap();
    }
    let best = db
        .insert_at(
            "decisions",
            json!({"summary": "connection pool timeout"}),
            now - Duration::days(1000),
        )
        .unwrap();
    let target = db
        .insert_at("context", json!({ "summary": FAINT_TWO_WORDS }), now)
        .unwrap();
    let unmatched = db
        .insert_at("context", json!({ "summary": NO_MATCH }), now)
        .unwrap();
    [best.id, target.id, unmatched.id]
}

/// Recall without the query-time chunk blend, which only rescores the
/// candidates that match the query best.
fn no_qtc() -> RecallConfig {
    RecallConfig {
        qtc: None,
        ..cli_config()
    }
}

/// The signal `name` in a result's explanation.
fn signal(result: &axil_core::RecallResult, name: &str) -> Option<f32> {
    result
        .explanation
        .signals
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| *v)
}

#[test]
fn a_linked_record_the_query_has_evidence_for_is_a_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("linked.axil");
    let db = open(&path, Arc::default(), true);
    let [best, target, unmatched] = out_of_reach(&db);
    let query = "connection pool timeout";

    let top = ids(&db, query, 5, no_qtc());
    assert_eq!(top.first(), Some(&best.to_string()));
    assert!(
        !top.contains(&target.to_string()),
        "unlinked, it is no candidate: {top:?}"
    );

    db.relate(&best, "relates_to", &target, None).unwrap();
    db.relate(&best, "relates_to", &unmatched, None).unwrap();
    let results = db.recall(query, 20, Some(no_qtc())).unwrap();
    let top: Vec<String> = results.iter().map(|r| r.record.id.to_string()).collect();
    assert_eq!(
        top[..2],
        [best.to_string(), target.to_string()],
        "linked to the best match and matching faintly, it is scored, and its \
         recency lifts it"
    );
    assert!(
        !top.contains(&unmatched.to_string()),
        "a link is no evidence: a record that matches nothing stays out, \
         however new: {top:?}"
    );
    // Its vector similarity is its own, as vector search would score it, and
    // the explanation says how it came in.
    let hit = results.iter().find(|r| r.record.id == target).unwrap();
    let similarity = signal(hit, "vector_similarity").unwrap();
    assert!(similarity > 0.0 && similarity < 0.2, "{similarity}");
    assert_eq!(hit.explanation.joined_via.as_deref(), Some("graph"));
    assert_eq!(results[0].explanation.joined_via, None, "a search hit");
}

#[test]
fn a_hubs_links_are_looked_at_closest_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.axil");
    let db = open(&path, Arc::default(), true);
    let [best, target, _] = out_of_reach(&db);
    // Linked first, so the oldest of the hub's links; then far more links
    // than are looked at per candidate, none of them matching.
    db.relate(&best, "relates_to", &target, None).unwrap();
    let now = Utc::now();
    for i in 0..300 {
        let noise = db
            .insert_at(
                "context",
                json!({ "summary": format!("{NO_MATCH} {i}") }),
                now,
            )
            .unwrap();
        db.relate(&best, "relates_to", &noise.id, None).unwrap();
    }

    let top = ids(&db, "connection pool timeout", 5, no_qtc());
    assert_eq!(top[..2], [best.to_string(), target.to_string()]);
}

#[test]
fn without_a_query_vector_a_linked_record_with_no_match_stays_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fts-graph.axil");
    // Full-text search and the graph: every joined record has similarity 0,
    // so only a keyword could be evidence for it.
    let db = Axil::open(&path)
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .with_graph_index(Arc::new(GraphEngine::open(&path).unwrap()))
        .build()
        .unwrap();
    let now = Utc::now();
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
            json!({ "summary": NO_MATCH }),
            now - Duration::hours(1),
        )
        .unwrap();
    db.relate(&hit.id, "relates_to", &fresh.id, None).unwrap();
    // A row with no text at all, linked too: nothing a search could match.
    let textless = db.insert("context", json!({"n": 5})).unwrap();
    db.relate(&hit.id, "relates_to", &textless.id, None)
        .unwrap();

    assert_eq!(
        ids(&db, "connection pool timeout", 5, no_qtc()),
        vec![hit.id.to_string()],
        "recency alone would rank the new record over the hit"
    );
}

#[test]
fn a_record_joined_through_a_link_does_not_decide_the_span() {
    use chrono::TimeZone;

    for timed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("link-span.axil");
        let mut builder = Axil::open(&path)
            .with_vector_index(Box::new(VectorEngine::open(&path, DIMS).unwrap()))
            .with_embedder(Box::new(SharedBag(Arc::default())))
            .with_graph_index(Arc::new(GraphEngine::open(&path).unwrap()));
        if timed {
            use axil_timeseries::AxilBuilderTimeSeriesExt;
            builder = builder.with_timeseries_engine().unwrap();
        }
        let db = builder.build().unwrap();
        // Records sharing a word with the query fill vector search's places
        // ahead of the March record; they are in another scope, so the
        // filter keeps them out of the list.
        april_distractors(&db);
        let best = db
            .insert_at(
                "decisions",
                json!({"summary": "connection pool timeout", "_scope": "team"}),
                Utc.with_ymd_and_hms(2026, 4, 3, 9, 0, 0).unwrap(),
            )
            .unwrap();
        // In March, linked to the best hit, and holding two of the three
        // query words beyond vector reach: it joins, but no search found it.
        let march = db
            .insert_at(
                "context",
                json!({ "summary": FAINT_TWO_WORDS, "_scope": "team" }),
                Utc.with_ymd_and_hms(2026, 3, 20, 9, 0, 0).unwrap(),
            )
            .unwrap();
        db.relate(&best.id, "relates_to", &march.id, None).unwrap();
        let cfg = RecallConfig {
            now: Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap(),
            scope_filter: vec!["team".to_string()],
            ..no_qtc()
        };

        // Everything the searches found is in April: the span is set aside
        // and the hit stays, the joined March record with it. Had the span
        // held, only the March record would be left.
        let results = db
            .recall("connection pool timeout in March", 5, Some(cfg))
            .unwrap();
        let top = joins(&results);
        assert_eq!(top.len(), 2, "timed={timed}: {top:?}");
        assert_eq!(results[0].record.id, best.id, "timed={timed}: {top:?}");
        assert_eq!(results[1].record.id, march.id, "timed={timed}: {top:?}");
        assert_eq!(top[1].1.as_deref(), Some("graph"), "timed={timed}");
    }
}

#[test]
fn recall_returns_no_entity_rows_its_candidates_link_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entities.axil");
    let db = open(&path, Arc::default(), true);
    for i in 0..5 {
        db.insert(
            "decisions",
            json!({ "summary": format!("AuthService raises the connection pool timeout {i}") }),
        )
        .unwrap();
    }
    assert!(
        !db.list("_entities").unwrap().is_empty(),
        "insert linked the records to an entity"
    );

    let results = db
        .recall(
            "AuthService connection pool timeout",
            20,
            Some(cli_config()),
        )
        .unwrap();
    let tables: Vec<&str> = results.iter().map(|r| r.record.table.as_str()).collect();
    assert_eq!(tables, vec!["decisions"; 5]);
}

/// A store with vectors and the time-series index.
fn open_timed(path: &std::path::Path) -> Axil {
    use axil_timeseries::AxilBuilderTimeSeriesExt;
    Axil::open(path)
        .with_vector_index(Box::new(VectorEngine::open(path, DIMS).unwrap()))
        .with_embedder(Box::new(SharedBag(Arc::default())))
        .with_timeseries_engine()
        .unwrap()
        .build()
        .unwrap()
}

/// 200 records stored in April 2026, each sharing one word with
/// "connection pool timeout": enough to fill recall's vector candidates.
fn april_distractors(db: &Axil) {
    use chrono::TimeZone;
    for i in 0..200 {
        db.insert_at(
            "notes",
            json!({ "summary": format!("connection alpha{i} beta{i} gamma{i} delta{i} eps{i}") }),
            Utc.with_ymd_and_hms(2026, 4, 2, 9, 0, 0).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn a_named_span_adds_the_records_stored_inside_it() {
    use chrono::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("span-source.axil");
    let db = open_timed(&path);
    april_distractors(&db);
    let march = |day| Utc.with_ymd_and_hms(2026, 3, day, 9, 0, 0).unwrap();
    let found = db
        .insert_at(
            "decisions",
            json!({"summary": "connection pool timeout"}),
            march(12),
        )
        .unwrap();
    // Holds every query word among many: vector search does not reach it.
    let unreached = db
        .insert_at("context", json!({ "summary": EVERY_WORD_LONG }), march(20))
        .unwrap();
    // Holds one query word ("pool") of the three the span's hit holds: no
    // evidence measured against what the searches found in the span.
    let one_word = db
        .insert_at("context", json!({ "summary": FAINT_MATCH }), march(22))
        .unwrap();
    // Matches nothing: being in the span is no evidence for it.
    let unmatched = db
        .insert_at("context", json!({ "summary": NO_MATCH }), march(25))
        .unwrap();
    let cfg = RecallConfig {
        now: Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap(),
        ..no_qtc()
    };

    assert!(
        !ids(&db, "connection pool timeout", 10, cfg.clone()).contains(&unreached.id.to_string())
    );
    let results = db
        .recall("connection pool timeout in March", 10, Some(cfg))
        .unwrap();
    let top: Vec<String> = results.iter().map(|r| r.record.id.to_string()).collect();
    assert_eq!(
        top,
        vec![found.id.to_string(), unreached.id.to_string()],
        "the span's records the query has evidence for are candidates, ranked \
         by the scorer; {} and {} are not",
        one_word.id,
        unmatched.id
    );
    assert_eq!(results[1].explanation.joined_via.as_deref(), Some("window"));
}

#[test]
fn without_a_query_vector_an_in_span_record_with_no_match_stays_out() {
    use axil_timeseries::AxilBuilderTimeSeriesExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fts-ts.axil");
    let db = Axil::open(&path)
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .with_timeseries_engine()
        .unwrap()
        .build()
        .unwrap();
    let now = Utc::now();
    let hit = db
        .insert_at(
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
    let cfg = RecallConfig { now, ..no_qtc() };

    assert_eq!(
        ids(&db, "connection pool timeout in the last 30 days", 5, cfg),
        vec![hit.id.to_string()],
        "fifty newer records in the span, none matching, would push the hit out"
    );
}

const WORDS_DIMS: usize = 384;

/// A bag of words with a dimension per word (FNV-1a hashed into 384), so
/// cosines follow word overlap with next to no collisions. The 32-dimension
/// bag folds the old notes' other words onto the query's and ranks them
/// over "auth fix shipped", so vector search would not find the answer.
struct Words;

impl TextEmbedder for Words {
    fn embed(&self, text: &str) -> axil_core::Result<Vec<f32>> {
        let mut v = vec![0.0f32; WORDS_DIMS];
        for word in text.split_whitespace() {
            let w = word
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            if w.is_empty() {
                continue;
            }
            let hash = w.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
            v[(hash % WORDS_DIMS as u64) as usize] += 1.0;
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            v.iter_mut().for_each(|x| *x /= norm);
        }
        Ok(v)
    }
}

/// Full-text search (vector search, without it) fills its list with old
/// records holding both query words; fresh records in the span hold only
/// the common one ("fix"). Returns the answer, which holds both and lies in
/// the span.
fn common_word_store(db: &Axil, now: chrono::DateTime<Utc>) -> axil_core::RecordId {
    let old: Vec<_> = (0..300)
        .map(|i| {
            (
                json!({ "summary": format!("auth fix note {i} for the login service") }),
                now - Duration::days(100 + i % 100),
            )
        })
        .collect();
    db.insert_batch_at("notes", old).unwrap();
    let answer = db
        .insert_at(
            "decisions",
            json!({"summary": "auth fix shipped"}),
            now - Duration::days(20),
        )
        .unwrap();
    let fresh: Vec<_> = (0..60)
        .map(|i| {
            (
                json!({ "summary": format!("quick fix for the flaky test {i}") }),
                now - Duration::hours(i + 1),
            )
        })
        .collect();
    db.insert_batch_at("context", fresh).unwrap();
    answer.id
}

#[test]
fn one_common_query_word_is_no_evidence_where_the_search_found_records_with_all() {
    use axil_timeseries::AxilBuilderTimeSeriesExt;

    let dir = tempfile::tempdir().unwrap();
    let fts_ts = dir.path().join("common-fts-ts.axil");
    let vec_ts = dir.path().join("common-vec-ts.axil");
    let every = dir.path().join("common-every.axil");
    let stores = [
        (
            "full-text and time",
            Axil::open(&fts_ts)
                .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&fts_ts).unwrap()))
                .with_timeseries_engine()
                .unwrap()
                .build()
                .unwrap(),
        ),
        (
            "vectors and time",
            Axil::open(&vec_ts)
                .with_vector_index(Box::new(VectorEngine::open(&vec_ts, WORDS_DIMS).unwrap()))
                .with_embedder(Box::new(Words))
                .with_timeseries_engine()
                .unwrap()
                .build()
                .unwrap(),
        ),
        (
            "every engine",
            Axil::open(&every)
                .with_vector_index(Box::new(VectorEngine::open(&every, DIMS).unwrap()))
                .with_embedder(Box::new(SharedBag(Arc::default())))
                .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&every).unwrap()))
                .with_graph_index(Arc::new(GraphEngine::open(&every).unwrap()))
                .with_timeseries_engine()
                .unwrap()
                .build()
                .unwrap(),
        ),
    ];
    let now = Utc::now();
    for (engines, db) in &stores {
        let answer = common_word_store(db, now);
        let results = db
            .recall(
                "auth fix in the last 30 days",
                5,
                Some(RecallConfig {
                    now,
                    ..cli_config()
                }),
            )
            .unwrap();
        let top: Vec<_> = results
            .iter()
            .map(|r| {
                (
                    r.record.data["summary"].as_str().unwrap(),
                    &r.explanation.joined_via,
                )
            })
            .collect();
        assert_eq!(results[0].record.id, answer, "{engines}: {top:?}");
        assert!(
            results.iter().all(|r| r.explanation.joined_via.is_none()),
            "{engines}: a record holding one of two words joined while every hit \
             held both: {top:?}"
        );
    }
}

/// Stores with the time-series index: full-text search alone, vectors
/// alone (on the word-hash embedder) and every engine.
fn span_stores(dir: &std::path::Path) -> Vec<(&'static str, Axil)> {
    use axil_timeseries::AxilBuilderTimeSeriesExt;
    let fts_ts = dir.join("span-fts-ts.axil");
    let vec_ts = dir.join("span-vec-ts.axil");
    let every = dir.join("span-every.axil");
    vec![
        (
            "full-text and time",
            Axil::open(&fts_ts)
                .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&fts_ts).unwrap()))
                .with_timeseries_engine()
                .unwrap()
                .build()
                .unwrap(),
        ),
        (
            "vectors and time",
            Axil::open(&vec_ts)
                .with_vector_index(Box::new(VectorEngine::open(&vec_ts, WORDS_DIMS).unwrap()))
                .with_embedder(Box::new(Words))
                .with_timeseries_engine()
                .unwrap()
                .build()
                .unwrap(),
        ),
        (
            "every engine",
            Axil::open(&every)
                .with_vector_index(Box::new(VectorEngine::open(&every, WORDS_DIMS).unwrap()))
                .with_embedder(Box::new(Words))
                .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&every).unwrap()))
                .with_graph_index(Arc::new(GraphEngine::open(&every).unwrap()))
                .with_timeseries_engine()
                .unwrap()
                .build()
                .unwrap(),
        ),
    ]
}

/// Each result's summary and the way it joined, for assertion messages.
fn joins(results: &[axil_core::RecallResult]) -> Vec<(String, Option<String>)> {
    results
        .iter()
        .map(|r| {
            (
                r.record.data["summary"].as_str().unwrap_or("").to_string(),
                r.explanation.joined_via.clone(),
            )
        })
        .collect()
}

/// Sixty fresh records in the last 60 hours, each holding the common query
/// word "fix" only.
fn fresh_fix_notes(db: &Axil, now: chrono::DateTime<Utc>) {
    let fresh: Vec<_> = (0..60)
        .map(|i| {
            (
                json!({ "summary": format!("quick fix for the flaky test {i}") }),
                now - Duration::hours(i + 1),
            )
        })
        .collect();
    db.insert_batch_at("context", fresh).unwrap();
}

#[test]
fn records_in_the_span_holding_one_keyword_stay_out_where_the_hit_inside_holds_both() {
    // Fewer old records hold both words than full-text search lists, so its
    // list fills with records holding one, and the fewest any hit held was
    // one keyword: the fresh notes holding "fix" joined beside the answer.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in span_stores(dir.path()) {
        let mut old = Vec::new();
        for i in 0..50 {
            old.push((
                json!({ "summary": format!("auth fix note {i} for the login service") }),
                now - Duration::days(100 + i % 100),
            ));
        }
        for i in 0..150 {
            old.push((
                json!({ "summary": format!("auth service login flow note {i}") }),
                now - Duration::days(100 + i % 100),
            ));
        }
        for i in 0..400 {
            old.push((
                json!({ "summary": format!("fix the flaky build step {i}") }),
                now - Duration::days(100 + i % 100),
            ));
        }
        db.insert_batch_at("notes", old).unwrap();
        let answer = db
            .insert_at(
                "decisions",
                json!({"summary": "auth fix shipped"}),
                now - Duration::days(20),
            )
            .unwrap();
        fresh_fix_notes(&db, now);
        let results = db
            .recall(
                "auth fix in the last 30 days",
                5,
                Some(RecallConfig {
                    now,
                    ..cli_config()
                }),
            )
            .unwrap();
        assert!(
            results.iter().all(|r| r.explanation.joined_via.is_none()),
            "{engines}: {:?}",
            joins(&results)
        );
        // Full-text search alone scores every one of its 160 hits the same
        // here and need not list the answer; then nothing it found lies in
        // the span and the span is set aside, as on the branch base.
        if engines != "full-text and time" {
            assert_eq!(
                results[0].record.id,
                answer.id,
                "{engines}: {:?}",
                joins(&results)
            );
        }
    }
}

#[test]
fn a_hit_the_filters_drop_sets_no_bar_for_the_span() {
    // A short record holding "auth" only, scoped global: a project-scoped
    // recall never returns it, and it set the bar at one keyword.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in span_stores(dir.path()) {
        let answer = common_word_store(&db, now);
        db.insert_at(
            "notes",
            json!({"summary": "auth", "_scope": "global"}),
            now - Duration::days(100),
        )
        .unwrap();
        let results = db
            .recall(
                "auth fix in the last 30 days",
                5,
                Some(RecallConfig {
                    now,
                    scope_filter: vec!["project".to_string()],
                    ..cli_config()
                }),
            )
            .unwrap();
        assert_eq!(
            results[0].record.id,
            answer,
            "{engines}: {:?}",
            joins(&results)
        );
        assert!(
            results.iter().all(|r| r.explanation.joined_via.is_none()),
            "{engines}: {:?}",
            joins(&results)
        );
    }
}

#[test]
fn one_weak_hit_in_the_span_does_not_open_it_to_records_holding_its_word() {
    // Inside the span the searches find the answer, holding both words, and
    // one fresh record holding "auth" alone. Measured against the weakest
    // hit inside, the bar is one keyword and the fresh notes holding "fix"
    // join; with full-text search alone, recency then puts them over the
    // answer. Measured against the hit holding the most, it is two.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in span_stores(dir.path()) {
        let mut old = Vec::new();
        for i in 0..100 {
            old.push((
                json!({ "summary": format!("auth fix note {i} for the login service") }),
                now - Duration::days(100 + i % 100),
            ));
        }
        for i in 0..20 {
            old.push((
                json!({ "summary": format!("auth login {i}") }),
                now - Duration::days(100 + i % 100),
            ));
        }
        for i in 0..300 {
            old.push((
                json!({ "summary": format!("fix build {i}") }),
                now - Duration::days(100 + i % 100),
            ));
        }
        db.insert_batch_at("notes", old).unwrap();
        db.insert_at(
            "notes",
            json!({"summary": "auth"}),
            now - Duration::hours(2),
        )
        .unwrap();
        let answer = db
            .insert_at(
                "decisions",
                json!({"summary": "auth fix shipped"}),
                now - Duration::days(20),
            )
            .unwrap();
        fresh_fix_notes(&db, now);
        let results = db
            .recall(
                "auth fix in the last 30 days",
                5,
                Some(RecallConfig {
                    now,
                    ..cli_config()
                }),
            )
            .unwrap();
        assert!(
            results.iter().any(|r| r.record.id == answer.id),
            "{engines}: {:?}",
            joins(&results)
        );
        assert!(
            results.iter().all(|r| r.explanation.joined_via.is_none()),
            "{engines}: {:?}",
            joins(&results)
        );
    }
}

#[test]
fn a_span_question_without_keywords_joins_the_span_s_closest_records() {
    // Every word of "what did we do" is a stop word, so the query has no
    // keywords and the bar for the span is none: with a search hit inside
    // the span ("we did reindex"), the span's closest records join. Before,
    // the bar was one keyword, which a query without keywords never meets.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in span_stores(dir.path()) {
        let old: Vec<_> = (0..300)
            .map(|i| {
                (
                    json!({ "summary": format!("we did the billing deploy {i}") }),
                    now - Duration::days(30 + i % 100),
                )
            })
            .collect();
        db.insert_batch_at("notes", old).unwrap();
        let week: Vec<_> = (0..30)
            .map(|i| {
                (
                    json!({ "summary": format!("thisweek item {i} on the search indexer") }),
                    now - Duration::hours(3 + 5 * i),
                )
            })
            .collect();
        db.insert_batch_at("context", week).unwrap();
        let reached: Vec<_> = (0..5)
            .map(|i| {
                (
                    json!({ "summary": format!("we did reindex {i}") }),
                    now - Duration::hours(4 + 7 * i),
                )
            })
            .collect();
        db.insert_batch_at("context", reached).unwrap();
        let results = db
            .recall(
                "what did we do in the last 7 days",
                20,
                Some(RecallConfig {
                    now,
                    ..cli_config()
                }),
            )
            .unwrap();
        assert!(
            results.iter().any(|r| {
                r.explanation.joined_via.as_deref() == Some("window")
                    && r.record.data["summary"]
                        .as_str()
                        .is_some_and(|t| t.starts_with("thisweek"))
            }),
            "{engines}: {:?}",
            joins(&results)
        );
    }
}

/// Stores with the graph index: full-text search alone, vectors alone (on
/// the word-hash embedder) and every engine but time.
fn link_stores(dir: &std::path::Path) -> Vec<(&'static str, Axil)> {
    let fts_graph = dir.join("link-fts-graph.axil");
    let vec_graph = dir.join("link-vec-graph.axil");
    let every = dir.join("link-every.axil");
    vec![
        (
            "full-text and graph",
            Axil::open(&fts_graph)
                .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&fts_graph).unwrap()))
                .with_graph_index(Arc::new(GraphEngine::open(&fts_graph).unwrap()))
                .build()
                .unwrap(),
        ),
        (
            "vectors and graph",
            Axil::open(&vec_graph)
                .with_vector_index(Box::new(
                    VectorEngine::open(&vec_graph, WORDS_DIMS).unwrap(),
                ))
                .with_embedder(Box::new(Words))
                .with_graph_index(Arc::new(GraphEngine::open(&vec_graph).unwrap()))
                .build()
                .unwrap(),
        ),
        (
            "every engine",
            Axil::open(&every)
                .with_vector_index(Box::new(VectorEngine::open(&every, WORDS_DIMS).unwrap()))
                .with_embedder(Box::new(Words))
                .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&every).unwrap()))
                .with_graph_index(Arc::new(GraphEngine::open(&every).unwrap()))
                .build()
                .unwrap(),
        ),
    ]
}

/// 300 old notes holding "auth" and "fix"; the answer, "auth fix shipped",
/// 20 days old; a hub hit "auth fix session", 30 days old, linked to 60
/// fresh notes holding "fix" alone.
fn common_word_hub(db: &Axil, now: chrono::DateTime<Utc>) {
    let old: Vec<_> = (0..300)
        .map(|i| {
            (
                json!({ "summary": format!("auth fix note {i} for the login service") }),
                now - Duration::days(100 + i % 100),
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
    let hub = db
        .insert_at(
            "sessions",
            json!({"summary": "auth fix session"}),
            now - Duration::days(30),
        )
        .unwrap();
    for i in 0..60 {
        let fresh = db
            .insert_at(
                "context",
                json!({ "summary": format!("quick fix for the flaky test {i}") }),
                now - Duration::hours(i + 1),
            )
            .unwrap();
        db.relate(&hub.id, "touched", &fresh.id, None).unwrap();
    }
}

/// Asserts that recall for `query` on the [`common_word_hub`] store puts
/// the answer first and none of the fresh notes in the top five.
fn answer_over_common_word_links(
    engines: &str,
    db: &Axil,
    query: &str,
    now: chrono::DateTime<Utc>,
) {
    let results = db
        .recall(query, 20, Some(RecallConfig { now, ..no_qtc() }))
        .unwrap();
    let top = joins(&results);
    assert_eq!(
        top[0].0, "auth fix shipped",
        "{engines}, {query:?}: {top:?}"
    );
    assert!(
        top.iter().take(5).all(|(s, _)| !s.starts_with("quick fix")),
        "{engines}, {query:?}: {top:?}"
    );
}

#[test]
fn fresh_links_holding_one_common_word_do_not_rank_over_the_answer() {
    // On a bar of one word for a link, the fresh notes holding "fix" alone
    // joined through the hub, and recency put them over the answer.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in link_stores(dir.path()) {
        common_word_hub(&db, now);
        answer_over_common_word_links(engines, &db, "auth fix", now);
    }
}

#[test]
fn a_query_word_said_twice_counts_once_toward_the_link_bar() {
    // Counted as often as the query says it, "fix" made the hub hold three
    // keywords and each fresh note two, enough to join over the answer.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in link_stores(dir.path()) {
        common_word_hub(&db, now);
        for query in ["fix fix auth", "fix auth fix", "auth auth fix"] {
            answer_over_common_word_links(engines, &db, query, now);
        }
    }
}

#[test]
fn a_record_several_seeds_link_to_is_measured_against_the_lowest_bar() {
    // 200 old notes hold "timeout"; the best hit holds all three query
    // words and a second hit, "pool sizing", one. A fresh record holding
    // "timeout" alone needs one word on a link from the second and two on
    // one from the best, so it joins wherever the second links to it,
    // whether the best does too or not.
    for (from_best, from_other, should_join) in [
        (true, true, true),
        (false, true, true),
        (true, false, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        for (engines, db) in link_stores(dir.path()) {
            let old: Vec<_> = (0..200)
                .map(|i| {
                    (
                        json!({ "summary": format!("timeout note {i} alpha beta") }),
                        now - Duration::days(1000),
                    )
                })
                .collect();
            db.insert_batch_at("notes", old).unwrap();
            let best = db
                .insert_at(
                    "decisions",
                    json!({"summary": "connection pool timeout"}),
                    now - Duration::days(1000),
                )
                .unwrap();
            let other = db
                .insert_at(
                    "decisions",
                    json!({"summary": "pool sizing"}),
                    now - Duration::days(900),
                )
                .unwrap();
            let linked = db
                .insert_at(
                    "context",
                    json!({
                        "summary": "timeout retry budget hosts lorem ipsum dolor sit amet \
                                    consectetur adipiscing elit"
                    }),
                    now,
                )
                .unwrap();
            if from_best {
                db.relate(&best.id, "relates_to", &linked.id, None).unwrap();
            }
            if from_other {
                db.relate(&other.id, "relates_to", &linked.id, None)
                    .unwrap();
            }
            let results = db
                .recall(
                    "connection pool timeout",
                    20,
                    Some(RecallConfig { now, ..no_qtc() }),
                )
                .unwrap();
            let joined = results.iter().find(|r| r.record.id == linked.id);
            assert_eq!(
                joined.map(|r| r.explanation.joined_via.as_deref()),
                should_join.then_some(Some("graph")),
                "{engines}, from the best {from_best}, from the other {from_other}: {:?}",
                joins(&results)
            );
        }
    }
}

#[test]
fn a_link_from_a_hit_joins_on_two_of_three_query_words_where_every_hit_holds_all() {
    // 200 old hits hold all three words; the record linked to the best hit
    // holds two. Measured against the hits, it was no evidence, though the
    // link from a hit that passed the filters relates it to the query.
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    for (engines, db) in &link_stores(dir.path()) {
        let hits: Vec<_> = (0..200)
            .map(|i| {
                let filler: Vec<String> = (0..20).map(|k| format!("f{i}y{k}")).collect();
                (
                    json!({ "summary": format!("connection pool timeout {}", filler.join(" ")) }),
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
                json!({ "summary": "pool timeout retry budget hosts lorem ipsum dolor sit amet consectetur adipiscing elit" }),
                now,
            )
            .unwrap();
        db.relate(&best.id, "relates_to", &linked.id, None).unwrap();
        let results = db
            .recall("connection pool timeout", 5, Some(no_qtc()))
            .unwrap();
        let joined = results.iter().find(|r| r.record.id == linked.id);
        assert_eq!(
            joined.and_then(|r| r.explanation.joined_via.as_deref()),
            Some("graph"),
            "{engines}: {:?}",
            joins(&results)
        );
    }
}

#[test]
fn a_span_the_searches_found_nothing_in_adds_nothing() {
    use chrono::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("span-aside.axil");
    let db = open_timed(&path);
    april_distractors(&db);
    let best = db
        .insert_at(
            "decisions",
            json!({"summary": "connection pool timeout"}),
            Utc.with_ymd_and_hms(2026, 4, 3, 9, 0, 0).unwrap(),
        )
        .unwrap();
    // The only record in March, unrelated to the query.
    let unrelated = db
        .insert_at(
            "context",
            json!({"summary": "the retry budget for hosts"}),
            Utc.with_ymd_and_hms(2026, 3, 20, 9, 0, 0).unwrap(),
        )
        .unwrap();
    let cfg = RecallConfig {
        now: Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap(),
        ..no_qtc()
    };

    // Everything the searches found is outside March: the span is set
    // aside, and a record only in it for its date does not take over.
    let top = ids(&db, "connection pool timeout in March", 10, cfg);
    assert_eq!(top.first(), Some(&best.id.to_string()));
    assert!(!top.contains(&unrelated.id.to_string()), "{top:?}");
}

#[test]
fn with_no_match_at_all_a_span_answers_with_its_records() {
    use axil_timeseries::AxilBuilderTimeSeriesExt;
    use chrono::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("span-only.axil");
    // Full-text search and time only: nothing to match "happened".
    let db = Axil::open(&path)
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .with_timeseries_engine()
        .unwrap()
        .build()
        .unwrap();
    let in_march = db
        .insert_at(
            "decisions",
            json!({"summary": "raise the pool size"}),
            Utc.with_ymd_and_hms(2026, 3, 12, 9, 0, 0).unwrap(),
        )
        .unwrap();
    db.insert_at(
        "decisions",
        json!({"summary": "drop the cache"}),
        Utc.with_ymd_and_hms(2026, 4, 2, 9, 0, 0).unwrap(),
    )
    .unwrap();
    // In March too, but with no text: no search could return it.
    db.insert_at(
        "decisions",
        json!({"n": 5}),
        Utc.with_ymd_and_hms(2026, 3, 14, 9, 0, 0).unwrap(),
    )
    .unwrap();
    let cfg = RecallConfig {
        now: Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap(),
        ..no_qtc()
    };

    assert!(ids(&db, "what happened", 5, cfg.clone()).is_empty());
    assert_eq!(
        ids(&db, "what happened in March", 5, cfg),
        vec![in_march.id.to_string()]
    );
}

#[test]
fn a_long_record_gets_a_vector_per_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turns.axil");
    let db = open(&path, Arc::default(), false);
    let mut turns: Vec<String> = (0..6)
        .map(|i| format!("user: tell me about topic{i} {}", "and more words ".repeat(30)))
        .collect();
    turns.insert(3, format!("assistant: {}", "the connection pool timeout is thirty seconds ".repeat(12)));
    let text = turns.join("\n");
    let session = db.insert("sessions", json!({ "full_text": text })).unwrap();

    let unit_count = |db: &Axil| -> usize {
        db.get(&session.id)
            .unwrap()
            .unwrap()
            .metadata
            .and_then(|m| m.get("_recall_chunk_ids").cloned())
            .and_then(|ids| ids.as_array().map(Vec::len))
            .unwrap_or(0)
    };
    let units = axil_core::util::recall_units(&text);
    assert_eq!(units.len(), turns.len(), "one unit per turn: {units:#?}");
    assert_eq!(unit_count(&db), units.len());

    // Re-splitting replaces the units rather than adding to them.
    assert_eq!(db.rebuild_recall_units().unwrap(), 1);
    assert_eq!(unit_count(&db), units.len());
    let hits = db
        .recall("connection pool timeout", 1, Some(cli_config()))
        .unwrap();
    assert_eq!(hits[0].record.id, session.id);
    // The piece that matched comes back with the hit.
    assert_eq!(hits[0].explanation.best_chunk.as_deref(), Some(turns[3].as_str()));
}

#[test]
fn a_short_keyword_inside_a_longer_word_is_no_evidence() {
    use axil_timeseries::AxilBuilderTimeSeriesExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("substring.axil");
    // No vectors: a keyword is the only evidence there is.
    let db = Axil::open(&path)
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .with_timeseries_engine()
        .unwrap()
        .build()
        .unwrap();
    let now = Utc::now();
    let hit = db
        .insert_at(
            "decisions",
            json!({"summary": "db migration rollback plan approved"}),
            now - Duration::days(20),
        )
        .unwrap();
    // "db" is inside "feedback", but no word of it.
    for i in 0..50 {
        db.insert_at(
            "notes",
            json!({ "summary": format!("feedback from the standup {i} about the offsite") }),
            now - Duration::hours(i + 1),
        )
        .unwrap();
    }
    let cfg = RecallConfig { now, ..no_qtc() };

    assert_eq!(
        ids(&db, "db migration in the last 30 days", 5, cfg),
        vec![hit.id.to_string()],
        "newer in-span notes that only hold the keyword inside a word would push the hit out"
    );
}

/// Dimensions of [`realistic`]: the bag's and one every text shares.
const REALISTIC_DIMS: usize = DIMS + 1;

/// The bag of words plus a dimension every text shares, so that two texts
/// with no word in common have a cosine of 0.5, as unrelated texts score
/// about 0.4 to 0.5 under a real embedding model, never 0.
fn realistic(text: &str) -> Vec<f32> {
    let mut v = bag(text);
    v.push(1.0);
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter_mut().for_each(|x| *x /= norm);
    v
}

struct Realistic;

impl TextEmbedder for Realistic {
    fn embed(&self, text: &str) -> axil_core::Result<Vec<f32>> {
        Ok(realistic(text))
    }
}

#[test]
fn under_realistic_cosines_a_record_that_matches_nothing_still_does_not_join() {
    use axil_timeseries::AxilBuilderTimeSeriesExt;
    use chrono::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("realistic.axil");
    let db = Axil::open(&path)
        .with_vector_index(Box::new(VectorEngine::open(&path, REALISTIC_DIMS).unwrap()))
        .with_embedder(Box::new(Realistic))
        .with_graph_index(Arc::new(GraphEngine::open(&path).unwrap()))
        .with_timeseries_engine()
        .unwrap()
        .build()
        .unwrap();
    let query = "connection pool timeout";
    assert!(
        (realistic(query)
            .iter()
            .zip(realistic(NO_MATCH))
            .map(|(a, b)| a * b)
            .sum::<f32>()
            - 0.5)
            .abs()
            < 1e-3,
        "no word in common: a cosine of 0.5, not 0"
    );
    april_distractors(&db);
    let at = |month, day| Utc.with_ymd_and_hms(2026, month, day, 9, 0, 0).unwrap();
    let best = db
        .insert_at("decisions", json!({ "summary": query }), at(3, 12))
        .unwrap();
    // Linked: one holding two of the three keywords beyond vector reach,
    // one matching nothing.
    let linked_faint = db
        .insert_at("context", json!({ "summary": FAINT_TWO_WORDS }), at(4, 9))
        .unwrap();
    let linked_unmatched = db
        .insert_at("context", json!({ "summary": NO_MATCH }), at(4, 9))
        .unwrap();
    db.relate(&best.id, "relates_to", &linked_faint.id, None)
        .unwrap();
    db.relate(&best.id, "relates_to", &linked_unmatched.id, None)
        .unwrap();
    // In the span: one holding every query word beyond vector reach, one
    // holding one of the three words the span's hit holds, one matching
    // nothing.
    let in_march_every_word = db
        .insert_at("context", json!({ "summary": EVERY_WORD_LONG }), at(3, 20))
        .unwrap();
    let in_march_faint = db
        .insert_at("context", json!({ "summary": FAINT_MATCH }), at(3, 22))
        .unwrap();
    let in_march_unmatched = db
        .insert_at("context", json!({ "summary": NO_MATCH }), at(3, 25))
        .unwrap();
    let cfg = RecallConfig {
        now: Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap(),
        ..no_qtc()
    };

    let linked: Vec<String> = ids(&db, query, 20, cfg.clone());
    assert!(linked.contains(&linked_faint.id.to_string()), "{linked:?}");
    assert!(
        !linked.contains(&linked_unmatched.id.to_string()),
        "a cosine of 0.5 is below every vector hit's: no evidence"
    );

    let results = db
        .recall("connection pool timeout in March", 10, Some(cfg))
        .unwrap();
    let in_span: Vec<String> = results.iter().map(|r| r.record.id.to_string()).collect();
    assert_eq!(in_span[0], best.id.to_string());
    assert!(
        in_span.contains(&in_march_every_word.id.to_string()),
        "{in_span:?}"
    );
    assert!(
        !in_span.contains(&in_march_faint.id.to_string()),
        "one word of the three the span's hit holds: {in_span:?}"
    );
    assert!(
        !in_span.contains(&in_march_unmatched.id.to_string()),
        "being in the span is no evidence: {in_span:?}"
    );
}

#[test]
fn a_hubs_oldest_link_is_looked_at_among_thousands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big-hub.axil");
    let db = open(&path, Arc::default(), true);
    let [best, target, _] = out_of_reach(&db);
    // The one link that matches is the oldest; more links follow than
    // recall used to look at per seed (the newest 2,000).
    db.relate(&best, "relates_to", &target, None).unwrap();
    let now = Utc::now();
    let noise: Vec<_> = (0..2_100)
        .map(|i| (json!({ "summary": format!("{NO_MATCH} {i}") }), now))
        .collect();
    for record in db.insert_batch_at("context", noise).unwrap() {
        db.relate(&best, "relates_to", &record.id, None).unwrap();
    }

    let top = ids(&db, "connection pool timeout", 5, no_qtc());
    assert_eq!(top[..2], [best.to_string(), target.to_string()]);
}

#[test]
fn entity_rows_take_no_place_among_a_seeds_links() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entity-links.axil");
    // No vectors: a seed's links are looked at newest first.
    let db = Axil::open(&path)
        .with_fts_index(Arc::new(axil_fts::FtsEngine::open(&path).unwrap()))
        .with_graph_index(Arc::new(GraphEngine::open(&path).unwrap()))
        .build()
        .unwrap();
    let now = Utc::now();
    // Old full-text hits enough to fill the search's 160 places ahead of a
    // record that holds one query word among many.
    let distractors: Vec<_> = (0..170)
        .map(|i| {
            (
                json!({ "summary": format!("connection pool timeout note {i}") }),
                now - Duration::days(1000),
            )
        })
        .collect();
    db.insert_batch_at("notes", distractors).unwrap();
    let hit = db
        .insert_at(
            "decisions",
            json!({"summary": "connection pool timeout"}),
            now - Duration::days(1),
        )
        .unwrap();
    // Linked first, so older than every entity row below; out of the
    // search's reach, its text longer than every hit's. It holds every
    // query word, more than half of the three the seed holds.
    let linked = db
        .insert_at(
            "context",
            json!({ "summary": format!("connection pool timeout: {FAINT_MATCH}") }),
            now,
        )
        .unwrap();
    db.relate(&hit.id, "relates_to", &linked.id, None).unwrap();
    // Built, as the first entity lookup of an insert builds it.
    db.storage().ensure_entity_key_index().unwrap();
    for i in 0..300 {
        let entity = db
            .insert(
                "_entities",
                json!({ "canonical_id": format!("entity-{i}"), "name": format!("entity {i}") }),
            )
            .unwrap();
        db.relate(&hit.id, "mentions", &entity.id, None).unwrap();
    }

    let results = db
        .recall("connection pool timeout", 5, Some(no_qtc()))
        .unwrap();
    let joined = results.iter().find(|r| r.record.id == linked.id);
    assert_eq!(
        joined.and_then(|r| r.explanation.joined_via.as_deref()),
        Some("graph"),
        "300 newer entity rows would fill the seed's share of its links: {:?}",
        results
            .iter()
            .map(|r| (&r.record.data["summary"], &r.explanation.joined_via))
            .collect::<Vec<_>>()
    );
    assert!(results.iter().all(|r| r.record.table != "_entities"));
}
