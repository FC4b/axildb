//! An index run that leaves the vectors for later: the code is found by its words
//! at once, and whoever makes the vectors can be cut off, overtaken or fail.

#![cfg(all(
    feature = "fts",
    feature = "graph",
    feature = "indexer",
    feature = "vector"
))]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axildb::fts::AxilBuilderFtsExt;
use axildb::graph::AxilBuilderGraphExt;
use axildb::indexer::later_vectors::{vectors_waiting, WaitingTexts};
use axildb::indexer::recall::search_code;
use axildb::indexer::{IndexConfig, ProjectIndexer};
use axildb::{Axil, AxilError, TextEmbedder};

/// A model that keeps what it was given, and can't take some of it.
#[derive(Clone, Default)]
struct Model {
    name: &'static str,
    seen: Arc<Mutex<Vec<String>>>,
    refuses: &'static str,
}

impl TextEmbedder for Model {
    fn embed(&self, text: &str) -> axildb::Result<Vec<f32>> {
        if !self.refuses.is_empty() && text.contains(self.refuses) {
            return Err(AxilError::InvalidQuery("refused".into()));
        }
        self.seen.lock().unwrap().push(text.to_string());
        if text.contains("empty_vector") {
            return Ok(vec![0.0; 4]);
        }
        Ok(vec![1.0, text.len() as f32 / 1000.0, 0.0, 1.0])
    }

    fn model_identity(&self) -> Option<String> {
        Some(self.name.to_string())
    }
}

fn open(path: &Path, model: &Model) -> Axil {
    let vector = axildb::vector::VectorEngine::open(path, 4).unwrap();
    Axil::open(path)
        .with_vector_index(Box::new(vector))
        .with_embedder(Box::new(model.clone()))
        .with_graph_engine()
        .unwrap()
        .with_fts_engine()
        .unwrap()
        .build()
        .unwrap()
}

struct Lab {
    root: tempfile::TempDir,
    dir: tempfile::TempDir,
    model: Model,
}

impl Lab {
    /// A project of `files` files with one function each.
    fn new(files: usize) -> Self {
        let lab = Self {
            root: tempfile::tempdir().unwrap(),
            dir: tempfile::tempdir().unwrap(),
            model: Model::default(),
        };
        lab.write(
            "Cargo.toml",
            "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n",
        );
        for i in 0..files {
            let text =
                format!("/// Count the crates on shelf {i}.\npub fn count_shelf_{i}() {{}}\n");
            lab.write(&format!("src/shelf_{i}.rs"), &text);
        }
        lab
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.root.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn open(&self) -> Axil {
        open(&self.dir.path().join("test.axil"), &self.model)
    }

    /// An index run that leaves the vectors for later.
    fn index(&self, db: &Axil) {
        let indexer = ProjectIndexer::new(db, IndexConfig::default()).with_vectors_later();
        match indexer.has_index() {
            true => indexer.index_incremental(self.root.path()),
            false => indexer.index_full(self.root.path()),
        }
        .unwrap();
    }

    fn take_seen(&self) -> Vec<String> {
        std::mem::take(&mut self.model.seen.lock().unwrap())
    }
}

/// Make all vectors that wait, in the same database.
fn finish(db: &Axil, model: &Model) -> usize {
    let mut made = 0;
    loop {
        let texts = WaitingTexts::read(db, 1_000).unwrap();
        if texts.is_empty() {
            return made;
        }
        let vectors = texts.embed(model, Duration::MAX, &mut |_| {}).unwrap();
        made += vectors.store(db).unwrap();
    }
}

/// What `axil doctor` has against the vectors.
fn missing(db: &Axil) -> Vec<String> {
    let problems = db.detect_problems().into_iter();
    let of_vectors = problems.filter(|p| p.detector.contains("embedding"));
    of_vectors.map(|p| p.message).collect()
}

/// The text of each row with a vector.
fn embedded(db: &Axil) -> BTreeSet<String> {
    let tables = [
        "_idx_code_proxies",
        "_idx_files",
        "_idx_modules",
        "_idx_project",
    ];
    let rows = tables.iter().flat_map(|table| db.list(table).unwrap());
    let rows = rows.filter(|row| db.has_embedding(&row.id));
    rows.filter_map(|row| Axil::embedding_text(&row)).collect()
}

#[test]
fn code_is_found_before_its_vectors_are_made_and_then_has_the_same() {
    let lab = Lab::new(3);
    let db = lab.open();
    lab.index(&db);
    assert_eq!(lab.take_seen(), Vec::<String>::new());
    let waiting = vectors_waiting(&db).unwrap();
    assert!(waiting > 3, "{waiting}");
    assert_eq!(db.vector_count(), Some(0));
    let hits = search_code(&db, "count the crates on shelf", 5)
        .unwrap()
        .hits;
    let found = hits.iter().filter(|hit| hit.symbol.is_some()).count();
    assert_eq!(found, 3, "{hits:?}");
    // It wouldn't do to send someone to `axil heal` now.
    assert_eq!(missing(&db), Vec::<String>::new());
    assert_eq!(db.reembed_missing_internal().unwrap(), (0, 0));

    assert_eq!(finish(&db, &lab.model), waiting);
    assert_eq!(vectors_waiting(&db).unwrap(), 0);
    assert_eq!(missing(&db), Vec::<String>::new());

    let at_once = Lab::new(3);
    let other = at_once.open();
    ProjectIndexer::new(&other, IndexConfig::default())
        .index_full(at_once.root.path())
        .unwrap();
    assert_eq!(embedded(&db), embedded(&other));
    assert_eq!(db.vector_count(), other.vector_count());
}

#[test]
fn a_query_runs_the_model_only_once_no_vector_waits() {
    let lab = Lab::new(2);
    let db = lab.open();
    lab.index(&db);
    let question = "why is nothing ever in stock";
    search_code(&db, question, 5).unwrap();
    assert_eq!(lab.take_seen(), Vec::<String>::new());
    finish(&db, &lab.model);
    lab.take_seen();
    search_code(&db, question, 5).unwrap();
    assert!(lab.take_seen().iter().any(|text| text == question));
}

#[test]
fn who_is_cut_off_loses_one_portion_and_another_goes_on() {
    let lab = Lab::new(200);
    let db = lab.open();
    lab.index(&db);
    let waiting = vectors_waiting(&db).unwrap();
    let texts = WaitingTexts::read(&db, 1).unwrap();
    drop(db);
    // The model runs with the database closed, and someone else has it.
    let mut seen = 0;
    let vectors = texts
        .embed(&lab.model, Duration::ZERO, &mut |count| seen += count)
        .unwrap();
    assert!(seen > 0 && seen < waiting, "{seen} of {waiting}");
    let db = lab.open();
    assert_eq!(vectors.store(&db).unwrap(), seen);
    assert_eq!(vectors_waiting(&db).unwrap(), waiting - seen);

    // Made, but never stored.
    let texts = WaitingTexts::read(&db, 1_000).unwrap();
    texts.embed(&lab.model, Duration::MAX, &mut |_| {}).unwrap();
    drop(db);
    let db = lab.open();
    assert_eq!(vectors_waiting(&db).unwrap(), waiting - seen);
    assert_eq!(finish(&db, &lab.model), waiting - seen);
    assert_eq!(missing(&db), Vec::<String>::new());
    // None of them is made again by a run that finds nothing new.
    lab.take_seen();
    lab.index(&db);
    assert_eq!(vectors_waiting(&db).unwrap(), 0);
}

/// Only as many as fit in the time, but always some.
#[test]
fn a_portion_ends_when_its_time_is_over() {
    let lab = Lab::new(200);
    let db = lab.open();
    lab.index(&db);
    let waiting = vectors_waiting(&db).unwrap();
    let texts = WaitingTexts::read(&db, waiting).unwrap();
    let vectors = texts
        .embed(&lab.model, Duration::ZERO, &mut |_| {})
        .unwrap();
    let stored = vectors.store(&db).unwrap();
    assert!(stored > 0 && stored < waiting, "{stored} of {waiting}");
    assert_eq!(vectors_waiting(&db).unwrap(), waiting - stored);
}

#[test]
fn a_file_that_changes_meanwhile_gets_the_vector_of_its_new_text() {
    let lab = Lab::new(2);
    let db = lab.open();
    lab.index(&db);
    let texts = WaitingTexts::read(&db, 1_000).unwrap();
    let old = texts.embed(&lab.model, Duration::MAX, &mut |_| {}).unwrap();

    lab.write(
        "src/shelf_0.rs",
        "/// Count what is left in the cellar.\npub fn count_shelf_0() {}\n",
    );
    fs::remove_file(lab.root.path().join("src/shelf_1.rs")).unwrap();
    lab.index(&db);
    old.store(&db).unwrap();
    let made_late = embedded(&db);
    assert!(
        !made_late.iter().any(|text| text.contains("cellar")),
        "{made_late:?}"
    );

    finish(&db, &lab.model);
    let texts = lab.take_seen();
    assert!(
        texts.iter().any(|text| text.contains("cellar")),
        "{texts:?}"
    );
    assert_eq!(missing(&db), Vec::<String>::new());
    let gone = db.detect_problems();
    assert!(
        !gone.iter().any(|p| p.detector == "orphaned_vectors"),
        "{gone:?}"
    );
}

#[test]
fn a_full_run_starts_the_waiting_anew() {
    let lab = Lab::new(2);
    let db = lab.open();
    lab.index(&db);
    let waiting = vectors_waiting(&db).unwrap();
    let indexer = ProjectIndexer::new(&db, IndexConfig::default()).with_vectors_later();
    indexer.index_full(lab.root.path()).unwrap();
    assert_eq!(vectors_waiting(&db).unwrap(), waiting);
    // One that makes them itself leaves none.
    let indexer = ProjectIndexer::new(&db, IndexConfig::default());
    indexer.index_full(lab.root.path()).unwrap();
    assert_eq!(vectors_waiting(&db).unwrap(), 0);
    assert_eq!(missing(&db), Vec::<String>::new());
}

#[test]
fn a_text_the_model_refuses_holds_up_no_other() {
    let mut lab = Lab::new(3);
    lab.model.refuses = "count_shelf_1";
    lab.write("src/empty.rs", "/// Nothing.\npub fn empty_vector() {}\n");
    let db = lab.open();
    lab.index(&db);
    let waiting = vectors_waiting(&db).unwrap();
    let texts = WaitingTexts::read(&db, 1_000).unwrap();
    let vectors = texts.embed(&lab.model, Duration::MAX, &mut |_| {}).unwrap();
    assert!(vectors.failed() >= 2, "{}", vectors.failed());
    assert_eq!(vectors.store(&db).unwrap(), waiting - vectors.failed());
    assert_eq!(vectors_waiting(&db).unwrap(), 0);
}

#[test]
fn a_model_that_takes_nothing_leaves_all_waiting() {
    let lab = Lab::new(2);
    let db = lab.open();
    lab.index(&db);
    let waiting = vectors_waiting(&db).unwrap();
    let broken = Model {
        refuses: " ",
        ..Model::default()
    };
    let texts = WaitingTexts::read(&db, 1_000).unwrap();
    assert!(texts.embed(&broken, Duration::MAX, &mut |_| {}).is_err());
    assert_eq!(vectors_waiting(&db).unwrap(), waiting);
}

/// Two models can have vectors of the same length that mean different things.
#[test]
fn vectors_of_another_model_are_not_stored() {
    let lab = Lab::new(2);
    let db = lab.open();
    lab.index(&db);
    let waiting = vectors_waiting(&db).unwrap();
    let other = Model {
        name: "other",
        ..Model::default()
    };
    let texts = WaitingTexts::read(&db, 1_000).unwrap();
    let vectors = texts.embed(&other, Duration::MAX, &mut |_| {}).unwrap();
    assert!(vectors.store(&db).is_err());
    assert_eq!(db.vector_count(), Some(0));
    assert_eq!(vectors_waiting(&db).unwrap(), waiting);
}

#[test]
fn nothing_waits_where_no_model_is() {
    let lab = Lab::new(2);
    let path = lab.dir.path().join("words.axil");
    let db = Axil::open(&path)
        .with_fts_engine()
        .unwrap()
        .build()
        .unwrap();
    lab.index(&db);
    assert_eq!(vectors_waiting(&db).unwrap(), 0);
}

/// Without a name for its model nobody could tell later whether it is the same.
#[test]
fn a_model_without_a_name_makes_the_vectors_at_once() {
    struct Nameless;
    impl TextEmbedder for Nameless {
        fn embed(&self, _: &str) -> axildb::Result<Vec<f32>> {
            Ok(vec![1.0, 0.0, 0.0, 1.0])
        }
    }
    let lab = Lab::new(2);
    let path = lab.dir.path().join("nameless.axil");
    let vector = axildb::vector::VectorEngine::open(&path, 4).unwrap();
    let db = Axil::open(&path)
        .with_vector_index(Box::new(vector))
        .with_embedder(Box::new(Nameless))
        .build()
        .unwrap();
    lab.index(&db);
    assert_eq!(vectors_waiting(&db).unwrap(), 0);
    assert!(db.vector_count().unwrap() > 2);
}
