//! The second half of an index run: the vectors of the code.
//!
//! The model takes nearly all of the time of a first index. Nobody has to wait
//! for it: the rest is stored before, and while the model runs the database is
//! free, so hooks and other commands find the code by its words meanwhile.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axildb::indexer::later_vectors::{vectors_waiting, WaitingTexts};
use axildb::Axil;
use serde_json::{json, Value};

use crate::detach::{spawn_detached, Log};
use crate::run_lock::{NotClaimed, RunLock};
use crate::{is_busy_chain, make_index_progress, open_waiting_for_writer, Output};

/// So few texts are embedded at once, with the database open: about as quick as
/// opening it again.
const FEW: usize = 128;

/// How long the model runs before the database is opened to keep its vectors.
/// Opening takes part of a second, in which a hook may have to wait.
const PORTION: Duration = Duration::from_secs(10);

/// More texts than the model embeds in a [`PORTION`].
const PORTION_TEXTS: usize = 4_096;

/// How long to wait for another process to let go of the database, such as one
/// that stores the code graph of a large project.
const PATIENCE: Duration = Duration::from_secs(600);

/// Whether rows wait for a vector that could be made here.
pub(crate) fn are_due(db: &Axil) -> bool {
    let has_model = db.embedder().is_some_and(|e| e.model_identity().is_some());
    has_model && vectors_waiting(db).is_ok_and(|waiting| waiting > 0)
}

/// What came of the vectors, as a command reports it.
#[derive(Default)]
struct Made {
    stored: usize,
    failed: usize,
}

/// Make the vectors that wait, if any do. Without them the index is as good as
/// stored, so what goes wrong is said, and is no error: the next run goes on.
/// Takes the database, to close it while the model runs.
pub(crate) fn make(
    db: Axil,
    db_path: &Path,
    open: impl Fn(&Path) -> Result<Axil>,
    out: &Output,
) -> Option<Value> {
    if !are_due(&db) {
        return None;
    }
    let waiting = vectors_waiting(&db).unwrap_or(0);
    let mut made = Made::default();
    let result = if waiting <= FEW {
        make_few(&db, &mut made)
    } else {
        // Two that do the same would only take longer.
        let _lock = match RunLock::take_over(&lock_path(db_path)) {
            Ok(lock) => Some(lock),
            Err(NotClaimed::Taken { .. }) => {
                return Some(json!({ "waiting": waiting, "reason": "already_running" }));
            }
            Err(NotClaimed::Failed(_)) => None,
        };
        out.status(&format!(
            "The code can be searched by its words now. Search by meaning needs {waiting} \
             vectors, which takes longer; the database is free meanwhile."
        ));
        make_many(db, db_path, waiting, open, out, &mut made)
    };
    let mut report = json!({ "made": made.stored, "failed": made.failed });
    if let Err(e) = result {
        errln!(
            "axil: warning: not all vectors of the code were made: {e:#}. It is searched by its \
             words until `axil index` has made the others."
        );
        report["error"] = json!(format!("{e:#}"));
    }
    Some(report)
}

/// Make the vectors an earlier run left for later. Whoever started this may still
/// have the database, so it is waited for.
pub(crate) fn go_on(
    db_path: &Path,
    open: impl Fn(&Path) -> Result<Axil>,
    out: &Output,
) -> Result<Option<Value>> {
    let db = open_patiently(|| open(db_path))?;
    Ok(make(db, db_path, open, out))
}

fn make_few(db: &Axil, made: &mut Made) -> Result<()> {
    let Some(embedder) = db.embedder() else {
        return Ok(());
    };
    loop {
        let texts = WaitingTexts::read(db, FEW)?;
        if texts.is_empty() {
            return Ok(());
        }
        let vectors = texts.embed(embedder, PORTION, &mut |_| {})?;
        made.stored += vectors.store(db)?;
        made.failed += vectors.failed();
    }
}

fn make_many(
    db: Axil,
    db_path: &Path,
    waiting: usize,
    open: impl Fn(&Path) -> Result<Axil>,
    out: &Output,
    made: &mut Made,
) -> Result<()> {
    let embedder = db
        .detached_embedder()
        .context("the embedding model can't run without the database")?;
    let progress = make_index_progress(out.quiet);
    progress.start(waiting);
    let mut done = 0;
    let mut texts = WaitingTexts::read(&db, PORTION_TEXTS)?;
    drop(db);
    while !texts.is_empty() {
        release(db_path);
        let vectors = texts.embed(embedder.as_ref(), PORTION, &mut |count| {
            for _ in 0..count {
                done += 1;
                progress.file_indexed(done, "vectors");
            }
        })?;
        let db = open_patiently(|| open(db_path))?;
        made.stored += vectors.store(&db)?;
        made.failed += vectors.failed();
        texts = WaitingTexts::read(&db, PORTION_TEXTS)?;
    }
    progress.finish();
    Ok(())
}

/// Let a daemon that lent the database, which is closed now, have it back: the
/// hooks ask it, and it answers nothing without the database.
pub(crate) fn release(db_path: &Path) {
    #[cfg(unix)]
    crate::daemon::lease::release(db_path);
    #[cfg(not(unix))]
    let _ = db_path;
}

fn open_patiently(open: impl Fn() -> Result<Axil>) -> Result<Axil> {
    let start = Instant::now();
    loop {
        match open_waiting_for_writer(&open) {
            Err(e) if is_busy_chain(&e) && start.elapsed() < PATIENCE => {}
            other => return other,
        }
    }
}

fn lock_path(db_path: &Path) -> PathBuf {
    db_path.with_file_name("index-vectors.lock")
}

/// Make the vectors that wait in a process of its own, which goes on when this
/// one has ended. Returns its log, which another run that is at it has too.
pub(crate) fn make_in_background(db_path: &Path) -> Result<PathBuf> {
    let exe = std::env::current_exe().context("failed to resolve current executable")?;
    // Absolute, since it runs in the directory of the database.
    let db_path = std::path::absolute(db_path)?;
    let dir = db_path.parent().unwrap_or(&db_path);
    let log = dir.join("index-vectors.log");
    match RunLock::take_over(&lock_path(&db_path)) {
        Ok(lock) => lock.hand_over(),
        Err(NotClaimed::Taken { .. }) => return Ok(log),
        Err(NotClaimed::Failed(_)) => {}
    }
    let args = [
        "--db".to_string(),
        db_path.to_string_lossy().into_owned(),
        "index".into(),
        "--only-vectors".into(),
    ];
    spawn_detached(&exe, &args, dir, Log::Errors(&log))
        .context("failed to start the run that makes the vectors")?;
    Ok(log)
}

/// For a command that someone waits for: make few vectors at once, and more in
/// the background. Takes the database, which that run needs.
pub(crate) fn make_or_start(
    db: Axil,
    db_path: &Path,
    open: impl Fn(&Path) -> Result<Axil>,
    out: &Output,
) -> Option<Value> {
    let waiting = vectors_waiting(&db).unwrap_or(0);
    if waiting <= FEW || !are_due(&db) {
        return make(db, db_path, open, out);
    }
    drop(db);
    Some(match make_in_background(db_path) {
        Ok(log) => json!({
            "waiting": waiting,
            "in_background": true,
            "log": log.display().to_string(),
        }),
        Err(e) => json!({ "waiting": waiting, "error": format!("{e:#}") }),
    })
}

#[cfg(all(test, feature = "vector"))]
mod tests {
    use std::sync::{Arc, Mutex};

    use axildb::indexer::{IndexConfig, ProjectIndexer};
    use axildb::{AxilError, TextEmbedder};

    use super::*;

    const QUIET: Output = Output {
        format: crate::OutputFormat::Json,
        quiet: true,
        jsonl: false,
    };

    type Meanwhile = Arc<Mutex<Option<Box<dyn FnMut() + Send>>>>;

    /// A model that does something of the test's while it runs.
    #[derive(Clone, Default)]
    struct Model {
        meanwhile: Meanwhile,
        is_broken: bool,
    }

    impl TextEmbedder for Model {
        fn embed(&self, text: &str) -> axildb::Result<Vec<f32>> {
            if let Some(mut meanwhile) = self.meanwhile.lock().unwrap().take() {
                meanwhile();
            }
            if self.is_broken {
                return Err(AxilError::InvalidQuery("no such model".into()));
            }
            Ok(vec![1.0, text.len() as f32, 0.0, 1.0])
        }

        fn model_identity(&self) -> Option<String> {
            Some("a model of the tests".into())
        }

        fn detached(&self) -> Option<Arc<dyn TextEmbedder>> {
            Some(Arc::new(self.clone()))
        }
    }

    struct Lab {
        dir: tempfile::TempDir,
        model: Model,
    }

    impl Lab {
        /// The index of a project of `files` files, whose vectors wait.
        fn new(files: usize, model: Model) -> Self {
            let lab = Self {
                dir: tempfile::tempdir().unwrap(),
                model,
            };
            let root = lab.dir.path().join("project");
            std::fs::create_dir(&root).unwrap();
            for i in 0..files {
                let text = format!("/// Shelf {i}.\npub fn count_shelf_{i}() {{}}\n");
                std::fs::write(root.join(format!("shelf_{i}.rs")), text).unwrap();
            }
            ProjectIndexer::new(&lab.open(), IndexConfig::default())
                .with_vectors_later()
                .index_full(&root)
                .unwrap();
            lab
        }

        fn path(&self) -> PathBuf {
            self.dir.path().join("test.axil")
        }

        fn try_open(&self, path: &Path) -> Result<Axil> {
            let vectors = axildb::vector::VectorEngine::open(path, 4)?;
            let builder = Axil::open(path).with_vector_index(Box::new(vectors));
            Ok(builder
                .with_embedder(Box::new(self.model.clone()))
                .build()?)
        }

        fn open(&self) -> Axil {
            self.try_open(&self.path()).unwrap()
        }

        fn waiting(&self) -> usize {
            vectors_waiting(&self.open()).unwrap()
        }

        fn make(&self) -> Option<Value> {
            make(
                self.open(),
                &self.path(),
                |path| self.try_open(path),
                &QUIET,
            )
        }

        fn while_the_model_runs(&self, does: impl FnMut() + Send + 'static) {
            *self.model.meanwhile.lock().unwrap() = Some(Box::new(does));
        }
    }

    #[test]
    fn the_database_is_free_while_the_model_runs() {
        let lab = Lab::new(100, Model::default());
        let waiting = lab.waiting();
        assert!(waiting > FEW, "{waiting}");
        let (path, seen) = (lab.path(), Arc::new(Mutex::new(None)));
        let told = seen.clone();
        lab.while_the_model_runs(move || {
            let db = Axil::open(&path).build().unwrap();
            *told.lock().unwrap() = Some(vectors_waiting(&db).unwrap());
        });
        let report = lab.make().unwrap();
        assert_eq!(*seen.lock().unwrap(), Some(waiting));
        assert_eq!(report, json!({ "made": waiting, "failed": 0 }));
        assert_eq!(lab.waiting(), 0);
        assert!(!lock_path(&lab.path()).exists());
        assert_eq!(lab.make(), None);
    }

    #[test]
    fn another_process_that_has_the_database_then_is_waited_for() {
        let lab = Lab::new(100, Model::default());
        let (path, other) = (lab.path(), Arc::new(Mutex::new(None)));
        let started = other.clone();
        lab.while_the_model_runs(move || {
            let db = Axil::open(&path).build().unwrap();
            *started.lock().unwrap() = Some(std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                drop(db);
            }));
        });
        let report = lab.make().unwrap();
        assert_eq!(report["error"], Value::Null, "{report}");
        other.lock().unwrap().take().unwrap().join().unwrap();
        assert_eq!(lab.waiting(), 0);
    }

    #[test]
    fn what_another_run_is_at_is_left_to_it() {
        let lab = Lab::new(100, Model::default());
        let waiting = lab.waiting();
        let other = RunLock::claim(&lock_path(&lab.path())).ok();
        let report = lab.make().unwrap();
        assert_eq!(
            report,
            json!({ "waiting": waiting, "reason": "already_running" })
        );
        drop(other);
        assert_eq!(lab.waiting(), waiting);
        // One that was stopped left its file, which is in nobody's way.
        std::fs::write(lock_path(&lab.path()), "1").unwrap();
        assert_eq!(lab.make().unwrap()["made"], waiting);
    }

    #[test]
    fn a_model_that_cannot_run_is_reported_and_tried_again_later() {
        for files in [3, 100] {
            let lab = Lab::new(files, Model::default());
            let waiting = lab.waiting();
            assert_eq!(waiting > FEW, files == 100);
            let broken = Lab {
                dir: lab.dir,
                model: Model {
                    is_broken: true,
                    ..Model::default()
                },
            };
            let report = broken.make().unwrap();
            let error = report["error"].as_str().unwrap();
            assert!(error.contains("no such model"), "{error}");
            assert_eq!(report["made"], 0);
            assert_eq!(broken.waiting(), waiting);
        }
    }
}
