//! Recall embeds the text of its best candidates at query time. What it
//! embeds is kept, so that the next recall, whatever it asks, does not run
//! the model over the same text again.
//!
//! - A second recall embeds nothing and answers exactly as the first.
//! - What was kept is used only for the text and the model it was made from.
//! - With a deadline, recall answers in time without the rescoring, and gets
//!   further with every call until it has it.
//! - The vectors can be made ahead, with the database closed meanwhile.

#![cfg(feature = "vector")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axildb::piece_vectors::embed_pieces;
use axildb::scoring::QtcConfig;
use axildb::{Axil, RecallConfig, TextEmbedder};
use axildb::vector::VectorEngine;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::json;

const DIMS: usize = 48;

/// Bag of words, counting what query-time chunking embeds.
#[derive(Clone)]
struct Bag {
    identity: Option<&'static str>,
    /// How long one text takes.
    pace: Duration,
    /// Texts embedded through `embed_batch`, the call query-time chunks use.
    texts: Arc<AtomicUsize>,
}

impl Bag {
    fn new(identity: Option<&'static str>) -> Self {
        Self {
            identity,
            pace: Duration::ZERO,
            texts: Arc::default(),
        }
    }

    fn slow(pace: Duration) -> Self {
        Self {
            pace,
            ..Self::new(Some("bag"))
        }
    }

    /// Texts embedded in batches since the last call.
    fn taken(&self) -> usize {
        self.texts.swap(0, Ordering::Relaxed)
    }
}

impl TextEmbedder for Bag {
    fn embed(&self, text: &str) -> axildb::Result<Vec<f32>> {
        let mut v = vec![0.0f32; DIMS];
        for word in text.split_whitespace() {
            let sum = word
                .bytes()
                .fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
            v[sum % DIMS] += 1.0;
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1.0);
        v.iter_mut().for_each(|x| *x /= norm);
        Ok(v)
    }

    fn embed_batch(&self, texts: &[&str]) -> axildb::Result<Vec<Vec<f32>>> {
        self.texts.fetch_add(texts.len(), Ordering::Relaxed);
        std::thread::sleep(self.pace * texts.len() as u32);
        texts.iter().map(|t| self.embed(t)).collect()
    }

    fn model_identity(&self) -> Option<String> {
        self.identity.map(str::to_string)
    }

    fn detached(&self) -> Option<Arc<dyn TextEmbedder>> {
        Some(Arc::new(self.clone()))
    }
}

fn open(path: &std::path::Path, bag: &Bag) -> Axil {
    Axil::open(path)
        .with_vector_index(Box::new(VectorEngine::open(path, DIMS).unwrap()))
        .with_embedder(Box::new(bag.clone()))
        .build()
        .unwrap()
}

/// `count` notes, the last one long enough for two chunks but too short to be
/// split at insert.
fn fill(db: &Axil, count: usize) -> Vec<axildb::Record> {
    let topics = ["pool", "timeout", "cache", "retry", "index", "hook", "lock"];
    (0..count)
        .map(|i| {
            let words: Vec<&str> = (0..6)
                .map(|k| topics[(i * k + i + k) % topics.len()])
                .collect();
            let mut text = format!("note {i} about {}", words.join(" "));
            if i + 1 == count {
                text.push_str(&" and the cache retry budget of the daemon".repeat(33));
                assert!((1200..1600).contains(&text.len()), "{}", text.len());
            }
            db.insert("notes", json!({ "summary": text })).unwrap()
        })
        .collect()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap()
}

fn config(deadline: Option<Instant>) -> RecallConfig {
    RecallConfig {
        qtc: Some(QtcConfig::default()),
        now: now(),
        deadline,
        ..Default::default()
    }
}

/// Everything about an answer that the kept vectors could change.
fn answer(db: &Axil, cfg: RecallConfig) -> Vec<(String, f32, Option<String>)> {
    db.recall("retry the cache when the pool is locked", 10, Some(cfg))
        .unwrap()
        .into_iter()
        .map(|r| (r.record.id.to_string(), r.score, r.explanation.best_chunk))
        .collect()
}

#[test]
fn a_second_recall_embeds_nothing_and_answers_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.axil");
    let bag = Bag::new(Some("bag"));
    let db = open(&path, &bag);
    fill(&db, 12);
    bag.taken();

    let first = answer(&db, config(None));
    // Eleven notes of one piece and one of two.
    assert_eq!(bag.taken(), 13);
    assert!(first.iter().any(|(_, _, snippet)| snippet.is_some()));
    assert_eq!(answer(&db, config(None)), first);
    assert_eq!(bag.taken(), 0);

    // Kept in the file, not in the handle.
    drop(db);
    let db = open(&path, &bag);
    bag.taken();
    assert_eq!(answer(&db, config(None)), first);
    assert_eq!(bag.taken(), 0);

    // The same answer as from an embedder nothing is kept for.
    drop(db);
    let nameless = Bag::new(None);
    let db = open(&path, &nameless);
    for _ in 0..2 {
        nameless.taken();
        assert_eq!(answer(&db, config(None)), first);
        assert_eq!(nameless.taken(), 13);
    }
}

#[test]
fn a_recall_told_to_keep_nothing_leaves_it_to_its_caller() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.axil");
    let bag = Bag::new(Some("bag"));
    let db = open(&path, &bag);
    fill(&db, 12);
    let hands_off = || RecallConfig {
        keep_vectors: false,
        ..config(None)
    };
    bag.taken();
    let first = answer(&db, hands_off());
    assert_eq!(bag.taken(), 13);
    // The handle has them, the file doesn't.
    assert_eq!(answer(&db, hands_off()), first);
    assert_eq!(bag.taken(), 0);
    assert_eq!(db.unembedded_pieces(100).unwrap().len(), 12);

    assert_eq!(db.keep_new_piece_vectors().unwrap(), 12);
    assert_eq!(db.keep_new_piece_vectors().unwrap(), 0);
    assert_eq!(answer(&db, hands_off()), first);
    assert_eq!(bag.taken(), 0);

    // An edited note's vectors, made and not kept yet, give way to the ones
    // made from its new text.
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir.path().join("memory.axil"), &bag);
    let notes = fill(&db, 12);
    answer(&db, hands_off());
    let edited = json!({ "summary": "cache retry cache retry pool" });
    db.update(&notes[3].id, edited).unwrap();
    let missing = db.unembedded_pieces(100).unwrap();
    let vectors = embed_pieces(&bag, &missing);
    let made = missing.iter().zip(&vectors);
    db.keep_piece_vectors(made.map(|(cut, v)| (cut, v.as_deref().unwrap())))
        .unwrap();
    db.keep_new_piece_vectors().unwrap();
    assert!(db.unembedded_pieces(100).unwrap().is_empty());
}

#[test]
fn only_what_changed_is_embedded_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.axil");
    let bag = Bag::new(Some("bag"));
    let db = open(&path, &bag);
    let notes = fill(&db, 12);
    answer(&db, config(None));

    let edited = json!({ "summary": "cache retry cache retry pool" });
    db.update(&notes[3].id, edited).unwrap();
    db.delete(&notes[4].id).unwrap();
    bag.taken();
    let after = answer(&db, config(None));
    assert_eq!(bag.taken(), 1);

    // Scored from its new text: as a database that keeps nothing scores it.
    drop(db);
    let nameless = Bag::new(None);
    assert_eq!(answer(&open(&path, &nameless), config(None)), after);

    // Another model's vectors are of no use to this one.
    let other = Bag::new(Some("another bag"));
    let db = open(&path, &other);
    other.taken();
    answer(&db, config(None));
    assert_eq!(other.taken(), 12);
    answer(&db, config(None));
    assert_eq!(other.taken(), 0);
}

#[test]
fn a_recall_with_a_deadline_answers_in_time_and_gets_further_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.axil");
    fill(&open(&path, &Bag::new(Some("bag"))), 12);
    let rescored = answer(&open(&path, &Bag::new(None)), config(None));
    let plain = {
        let cfg = RecallConfig {
            qtc: None,
            ..config(None)
        };
        answer(&open(&path, &Bag::new(None)), cfg)
    };
    assert_ne!(plain, rescored);

    // The whole window takes 13 × 40 ms; a call has 200.
    let slow = Bag::slow(Duration::from_millis(40));
    let db = open(&path, &slow);
    let mut embedded = 0;
    let mut calls = 0;
    loop {
        calls += 1;
        assert!(calls <= 100, "no progress: {embedded} texts embedded");
        let deadline = Instant::now() + Duration::from_millis(200);
        let got = answer(&db, config(Some(deadline)));
        let new = slow.taken();
        embedded += new;
        if got == rescored {
            break;
        }
        // Without all of it there is none of it: blended and plain scores
        // do not mix.
        assert_eq!(got, plain, "call {calls}");
        assert!(new <= 5, "call {calls} embedded {new} texts in 200 ms");
    }
    assert!(calls > 1, "the deadline cut nothing short");
    assert_eq!(embedded, 13, "nothing was embedded twice");

    // With everything at hand, a deadline that has passed cuts nothing.
    assert_eq!(answer(&db, config(Some(Instant::now()))), rescored);
    assert_eq!(slow.taken(), 0);
}

#[test]
fn vectors_can_be_made_ahead_with_the_database_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.axil");
    let bag = Bag::new(Some("bag"));
    let notes = fill(&open(&path, &bag), 13);
    let db = open(&path, &bag);

    // The newest first, and as many as asked for.
    let some = db.unembedded_pieces(5).unwrap();
    let mut newest: Vec<_> = notes.iter().collect();
    newest.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
    assert!(some
        .iter()
        .map(|p| &p.id)
        .eq(newest.iter().take(5).map(|r| &r.id)));

    let missing = db.unembedded_pieces(100).unwrap();
    assert_eq!(missing.len(), 13);
    let embedder = db.detached_embedder().unwrap();
    drop(db);
    let vectors = embed_pieces(embedder.as_ref(), &missing);
    let db = open(&path, &bag);
    // One was deleted in the meantime: nothing is kept for it.
    db.delete(&notes[0].id).unwrap();
    let kept = db
        .keep_piece_vectors(
            missing
                .iter()
                .zip(&vectors)
                .map(|(pieces, vectors)| (pieces, vectors.as_deref().unwrap())),
        )
        .unwrap();
    assert_eq!(kept, 12);
    assert!(db.unembedded_pieces(100).unwrap().is_empty());

    bag.taken();
    let prepared = answer(&db, config(None));
    assert_eq!(bag.taken(), 0);

    // An embedder without an identity embeds it all for each recall and has
    // nothing to prepare for. The answer is the same.
    drop(db);
    let db = open(&path, &Bag::new(None));
    assert_eq!(answer(&db, config(None)), prepared);
    assert!(db.unembedded_pieces(100).unwrap().is_empty());
}
