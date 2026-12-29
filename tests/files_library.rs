//! The library of documents: what it holds stays true to the files, whatever
//! happens to them.

#![cfg(all(feature = "files", feature = "fts", feature = "vector"))]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axildb::files::{Answers, Failure, Library, Limits, Question, Report};
use axildb::fts::FtsEngine;
use axildb::plugin::{TextEmbedder, VectorIndex};
use axildb::vector::VectorEngine;
use axildb::{Axil, AxilError, Record, RecordId};

const WIDTH: usize = 64;

/// Texts that share words get vectors close to each other.
#[derive(Default)]
struct Words {
    calls: AtomicUsize,
    /// Refuses texts with this in them.
    refuses: Option<&'static str>,
}

impl TextEmbedder for Words {
    fn embed(&self, text: &str) -> axildb::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.refuses.is_some_and(|word| text.contains(word)) {
            return Err(AxilError::plugin("no"));
        }
        let mut vector = vec![0.01; WIDTH];
        for word in text.split(|c: char| !c.is_alphanumeric()) {
            let word = word.to_lowercase();
            let hash = word
                .bytes()
                .fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
            vector[hash % WIDTH] += 1.0;
        }
        let length = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
        vector.iter_mut().for_each(|v| *v /= length);
        Ok(vector)
    }
}

struct Room {
    dir: tempfile::TempDir,
    library: Library,
}

fn open(path: &Path) -> axildb::Result<Axil> {
    Axil::open(path)
        .with_vector_index(Box::new(VectorEngine::open(path, WIDTH)?))
        .with_fts_index(Arc::new(FtsEngine::open(path)?))
        .build()
}

impl Room {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("papers")).unwrap();
        let library = Library::new(dir.path().join("files.axil"), Box::new(open));
        Self { dir, library }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("papers").join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn sync(&self) -> Report {
        self.library.sync(&mut |_| {}).unwrap()
    }

    fn embed(&self) -> usize {
        let embedder = Words::default();
        self.library.embed(&embedder, &mut |_| {}).unwrap()
    }

    fn ask(&self, text: &str) -> Answers {
        let question = Question {
            text,
            limit: 5,
            file: None,
            bytes: None,
        };
        let embedder = Words::default();
        self.library.search(&question, Some(&embedder)).unwrap()
    }

    /// The ids of the passages that have `word`.
    fn having(&self, word: &str) -> HashSet<String> {
        let db = open(self.library.path()).unwrap();
        let found = db.search_text(word, 100).unwrap();
        found.into_iter().map(|(record, _)| record.id.0).collect()
    }

    /// How many documents, passages and vectors there are.
    fn counts(&self) -> [usize; 3] {
        let db = open(self.library.path()).unwrap();
        let count = |table| db.count(table).unwrap();
        [
            count("_files_docs"),
            count("_files_passages"),
            db.vector_count().unwrap(),
        ]
    }
}

/// The file names in a list of paths.
fn names(paths: &[String]) -> Vec<&str> {
    let name = |path| Path::new(path).file_name()?.to_str();
    paths.iter().filter_map(name).collect()
}

#[test]
fn what_did_not_change_is_not_read_again() {
    let room = Room::new();
    room.write("a.md", "# Port\n\nThe quay opens at seven.");
    room.write("deep/b.txt", "Boats are painted in spring.");
    room.write("c.rtf", "no");
    room.write(".hidden/d.txt", "secret");
    room.write("~$a.docx", "lock");
    room.library.add(&[room.path("")]).unwrap();

    let first = room.sync();
    assert_eq!(names(&first.added), ["a.md", "b.txt"]);
    assert_eq!(
        first.other_kinds.into_iter().collect::<Vec<_>>(),
        [(".rtf".into(), 1)]
    );
    assert_eq!((first.passages, first.failed.len()), (2, 0));
    assert_eq!(room.having("quay").len(), 1);
    assert_eq!(room.having("secret").len(), 0);
    assert_eq!(room.embed(), 2);

    let before = (room.having("quay"), room.counts());
    let second = room.sync();
    assert_eq!((second.unchanged, second.passages), (2, 0));
    assert!(second.added.is_empty() && second.changed.is_empty() && second.gone.is_empty());
    assert_eq!(room.embed(), 0);
    assert_eq!((room.having("quay"), room.counts()), before);
    assert_eq!(room.counts(), [2, 2, 2]);
}

#[test]
fn a_changed_file_replaces_what_it_was() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.write("b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    room.embed();
    room.write("a.txt", "The quay is closed for good.");
    let report = room.sync();
    assert_eq!(
        (names(&report.changed), report.unchanged),
        (vec!["a.txt"], 1)
    );
    assert_eq!(room.having("seven").len(), 0);
    assert_eq!(room.having("closed").len(), 1);
    assert_eq!(room.counts(), [2, 2, 1]);
    assert_eq!(room.embed(), 1);
    assert_eq!(room.counts(), [2, 2, 2]);

    // Written again as it is: a new time, the same document.
    let same = room.having("closed");
    std::thread::sleep(std::time::Duration::from_millis(20));
    room.write("a.txt", "The quay is closed for good.");
    let report = room.sync();
    assert_eq!((report.changed.len(), report.unchanged), (0, 2));
    assert_eq!(room.having("closed"), same);
}

#[test]
fn a_moved_file_keeps_its_passages_and_a_renamed_one_gets_new_ones() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven every day.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    room.embed();
    let same = room.having("quay");

    fs::create_dir(room.path("old")).unwrap();
    fs::rename(room.path("a.txt"), room.path("old/a.txt")).unwrap();
    let report = room.sync();
    assert_eq!(
        (names(&report.moved), report.gone.len()),
        (vec!["a.txt"], 0)
    );
    assert_eq!(
        (room.having("quay"), room.counts()),
        (same.clone(), [1, 1, 1])
    );

    // A copy, under whatever name.
    fs::copy(room.path("old/a.txt"), room.path("copy of a.txt")).unwrap();
    let report = room.sync();
    assert_eq!(names(&report.copies), ["copy of a.txt"]);
    assert_eq!(report.moved.len(), 0);
    assert_eq!(
        (room.having("quay"), room.counts()),
        (same.clone(), [1, 1, 1])
    );
    assert_eq!(room.library.list().unwrap()[0].files.len(), 2);

    // The name is a part of what a passage is found by.
    fs::remove_file(room.path("old/a.txt")).unwrap();
    fs::rename(room.path("copy of a.txt"), room.path("opening.txt")).unwrap();
    let report = room.sync();
    assert_eq!(names(&report.moved), ["opening.txt"]);
    assert_eq!((report.gone.len(), report.passages), (1, 0));
    assert_ne!(room.having("quay"), same);
    assert_eq!(room.having("opening").len(), 1);
    assert_eq!(room.counts(), [1, 1, 0]);
}

#[test]
fn a_deleted_file_goes_but_not_with_its_drive() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.write("b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    fs::remove_file(room.path("a.txt")).unwrap();
    let report = room.sync();
    assert_eq!((names(&report.gone), report.unchanged), (vec!["a.txt"], 1));
    assert_eq!(room.counts(), [1, 1, 0]);

    let away = room.dir.path().join("away");
    fs::rename(room.path(""), &away).unwrap();
    let report = room.sync();
    assert_eq!((report.gone.len(), report.warnings.len()), (0, 1));
    assert_eq!(room.having("spring").len(), 1);
    fs::rename(&away, room.path("")).unwrap();
    assert_eq!(room.sync().unchanged, 1);
}

#[test]
fn a_file_that_cannot_be_read_says_so_once_and_is_tried_when_it_changes() {
    let room = Room::new();
    room.write("a.pdf", "not a PDF");
    room.write("b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    let report = room.sync();
    assert_eq!(
        (report.failed.len(), names(&report.added)),
        (1, vec!["b.txt"])
    );
    assert!(report.failed[0].why.contains("no PDF in it"));
    assert_eq!(room.sync().failed.len(), 0);
    let list = room.library.list().unwrap();
    assert!(list[0].error.as_ref().unwrap().contains("no PDF in it"));

    let tides = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/files/tides.pdf");
    fs::copy(tides, room.path("a.pdf")).unwrap();
    let report = room.sync();
    assert_eq!(names(&report.changed), ["a.pdf"]);
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].why.contains("picture"));
    assert_eq!(room.having("Marine").len(), 1);
    // Japanese is found by a part of a sentence.
    let list = room.library.list().unwrap();
    assert_eq!((list[0].passages, list[0].error.is_none()), (4, true));
}

#[test]
fn only_what_was_added_can_be_removed() {
    let room = Room::new();
    room.write("one/a.txt", "The quay opens at seven.");
    room.write("two/b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("one/a.txt")]).unwrap();
    room.library
        .add(&[room.path("one"), room.path("two")])
        .unwrap();
    // The folder took in its file, and has it once.
    assert_eq!(names(&room.library.sources().unwrap()), ["one", "two"]);
    room.library
        .add(&[room.path("one/a.txt"), room.path("two")])
        .unwrap();
    assert_eq!(room.library.sources().unwrap().len(), 2);
    assert_eq!(room.sync().added.len(), 2);

    let why = room.library.remove(&room.path("one/a.txt")).unwrap_err();
    assert!(why.to_string().contains("was added with"), "{why}");
    // Nor the folder above them.
    for other in ["three", ""] {
        let why = room.library.remove(&room.path(other)).unwrap_err();
        assert!(why.to_string().contains("was not added"), "{why}");
    }
    assert_eq!(room.library.remove(&room.path("one")).unwrap(), 1);
    assert_eq!((room.having("quay").len(), room.counts()), (0, [1, 1, 0]));
    assert!(room.path("one/a.txt").exists());
    assert_eq!(room.sync().unchanged, 1);

    // What is no longer there can be removed too, however it is written.
    fs::remove_dir_all(room.path("two")).unwrap();
    assert_eq!(room.library.remove(&room.path("one/../two")).unwrap(), 1);
    assert!(room.library.sources().unwrap().is_empty());

    let missing = room.library.add(&[room.path("three")]).unwrap_err();
    assert!(missing.to_string().contains("three"), "{missing}");
    room.write("d.rtf", "x");
    let kind = room.library.add(&[room.path("d.rtf")]).unwrap_err();
    assert!(kind.to_string().contains(".rtf"), "{kind}");
}

#[test]
fn a_text_the_model_refuses_stops_nothing() {
    let room = Room::new();
    for n in 0..5 {
        room.write(
            &format!("{n}.txt"),
            &format!("Boat {n} is painted in spring."),
        );
    }
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    let picky = Words {
        refuses: Some("Boat 0"),
        ..Words::default()
    };
    assert_eq!(room.library.embed(&picky, &mut |_| {}).unwrap(), 4);
    // Once each, and once more to see whether the model works at all.
    assert!((5..=6).contains(&picky.calls.load(Ordering::Relaxed)));
    let broken = Words {
        refuses: Some(""),
        ..Words::default()
    };
    // Also with a single text left.
    assert!(room.library.embed(&broken, &mut |_| {}).is_err());
    assert_eq!(room.embed(), 1);
    assert_eq!(room.library.embed(&broken, &mut |_| {}).unwrap(), 0);
}

/// The files of the library by name, each with its first passage's text.
fn held(room: &Room) -> Vec<(String, usize)> {
    let list = room.library.list().unwrap();
    let files = list.iter().flat_map(|doc| {
        let of = |path: &String| {
            (
                names(std::slice::from_ref(path))[0].to_owned(),
                doc.passages,
            )
        };
        doc.files.iter().map(of).collect::<Vec<_>>()
    });
    let mut files: Vec<_> = files.collect();
    files.sort_unstable();
    files
}

#[test]
fn files_that_change_places_are_all_kept() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.write("b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    fs::rename(room.path("a.txt"), room.path("c")).unwrap();
    fs::rename(room.path("b.txt"), room.path("a.txt")).unwrap();
    fs::rename(room.path("c"), room.path("b.txt")).unwrap();
    room.sync();
    assert_eq!(held(&room), [("a.txt".into(), 1), ("b.txt".into(), 1)]);
    assert_eq!(
        (room.having("quay").len(), room.having("boats").len()),
        (1, 1)
    );
    let found = room.ask("When does the quay open?");
    assert_eq!(sources(&found)[0], "b.txt, line 1");
    assert_eq!(room.sync().unchanged, 2);

    // A copy is made, and what it was made of is changed.
    fs::copy(room.path("a.txt"), room.path("copy.txt")).unwrap();
    room.write("a.txt", "Boats are painted blue in autumn.");
    room.sync();
    assert_eq!(held(&room).len(), 3);
    assert_eq!(room.having("spring").len(), 1);
    assert_eq!(room.having("autumn").len(), 1);
    // The copy is found by its own name now.
    assert_eq!(room.having("copy").len(), 1);
    assert_eq!(room.sync().unchanged, 3);
    assert_eq!(room.counts()[..2], [3, 3]);
}

#[test]
fn a_copy_is_not_found_by_the_name_of_a_file_that_is_gone() {
    let room = Room::new();
    room.write(
        "one/secret_report.txt",
        "The quay opens at seven every day.",
    );
    room.write("two/public.txt", "The quay opens at seven every day.");
    room.library.add(&[room.path("one")]).unwrap();
    room.sync();
    room.library.add(&[room.path("two")]).unwrap();
    assert_eq!(room.sync().copies.len(), 1);
    assert_eq!(room.having("secret").len(), 1);
    // At once, and without the file.
    fs::rename(room.path("two"), room.path("away")).unwrap();
    room.library.remove(&room.path("one")).unwrap();
    assert_eq!(
        (room.having("secret").len(), room.having("public").len()),
        (0, 1)
    );
    assert_eq!(held(&room), [("public.txt".into(), 1)]);
    fs::rename(room.path("away"), room.path("two")).unwrap();
    assert_eq!((room.sync().unchanged, room.embed()), (1, 1));
    assert_eq!(room.counts(), [1, 1, 1]);
}

#[test]
fn the_same_bytes_are_read_as_what_each_file_is() {
    let room = Room::new();
    room.write("a.pdf", "Name,Value\nQuay,42\n");
    room.write("b.csv", "Name,Value\nQuay,42\n");
    room.library.add(&[room.path("")]).unwrap();
    let report = room.sync();
    assert_eq!(
        (names(&report.added), report.failed.len()),
        (vec!["b.csv"], 1)
    );
    assert_eq!(held(&room), [("a.pdf".into(), 0), ("b.csv".into(), 1)]);
}

#[test]
fn two_runs_at_once_keep_what_is_newest() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    // While one run reads, a file it takes for gone is back, and one it has
    // read is changed; another run sees both.
    fs::remove_file(room.path("a.txt")).unwrap();
    room.write("b.txt", "Boats are painted in spring.");
    let mut is_done = false;
    room.library
        .sync(&mut |_| {
            if !std::mem::replace(&mut is_done, true) {
                room.write("a.txt", "The quay opens at eight.");
                room.write("b.txt", "Boats are painted in the late autumn.");
                assert_eq!(room.sync().added.len(), 1);
            }
        })
        .unwrap();
    assert_eq!(held(&room), [("a.txt".into(), 1), ("b.txt".into(), 1)]);
    assert_eq!(
        (room.having("eight").len(), room.having("autumn").len()),
        (1, 1)
    );
    assert_eq!(room.having("spring").len(), 0);
    assert_eq!(room.sync().unchanged, 2);
}

#[test]
fn a_stopped_deletion_harms_no_search_and_is_finished_by_the_next_run() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.write("b.txt", "Boats lie at the quay.");
    room.write("c.txt", "Nets are mended in winter.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    fs::remove_file(room.path("a.txt")).unwrap();
    {
        // As it is between the two steps of deleting it.
        let db = open(room.library.path()).unwrap();
        let docs = db.list("_files_docs").unwrap();
        let mut doc = docs
            .into_iter()
            .find(|d| d.data["name"] == "a.txt")
            .unwrap();
        doc.data["files"] = serde_json::json!([]);
        db.replace_internal_batch(&[doc]).unwrap();
    }
    // And a vector that outlived its passage, while others have none yet.
    let vectors = VectorEngine::open(room.library.path(), WIDTH).unwrap();
    vectors.add(RecordId::new(), &[0.1; WIDTH]).unwrap();
    drop(vectors);
    let question = Question {
        text: "quay",
        limit: 1,
        file: None,
        bytes: None,
    };
    let found = room.library.search(&question, None).unwrap();
    assert_eq!(sources(&found), ["b.txt, line 1"]);
    assert_eq!(room.ask("When does the quay open?").documents, 2);
    room.sync();
    let [docs, passages, vectors] = room.counts();
    // The question gave the passage with its words a vector.
    assert_eq!((docs, passages, vectors), (2, 2, 1));
}

#[test]
fn a_file_deleted_while_it_was_read_does_not_come_back() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.write("b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    let mut is_done = false;
    let report = room.library.sync(&mut |_| {
        if !std::mem::replace(&mut is_done, true) {
            room.sync();
            fs::remove_file(room.path("a.txt")).unwrap();
            room.write("b.txt", "Boats are painted in the late autumn.");
            room.sync();
            room.write("b.txt", "Boats are not painted any more.");
        }
    });
    let report = report.unwrap();
    assert_eq!(held(&room), [("b.txt".into(), 1)]);
    assert_eq!(room.having("spring").len(), 0);
    let is_told =
        |failed: &Failure| failed.path.ends_with("b.txt") && failed.why.contains("changed");
    assert!(report.failed.iter().any(is_told), "{report:?}");
    assert_eq!(names(&room.sync().changed), ["b.txt"]);
}

#[test]
fn a_file_that_became_a_folder_is_gone() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    room.write("sub/b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    fs::remove_file(room.path("a.txt")).unwrap();
    room.write("a.txt/c.txt", "The kitchen closes at nine.");
    fs::remove_dir_all(room.path("sub")).unwrap();
    room.write("sub", "no longer a folder");
    let report = room.sync();
    assert_eq!(names(&report.gone), ["a.txt", "b.txt"]);
    assert_eq!(room.having("quay").len() + room.having("spring").len(), 0);

    // The same if it was added itself.
    room.write("box/in.txt", "The lamp is green.");
    let library = Library::new(room.dir.path().join("two.axil"), Box::new(open));
    library.add(&[room.path("box")]).unwrap();
    assert_eq!(library.sync(&mut |_| {}).unwrap().added.len(), 1);
    fs::remove_dir_all(room.path("box")).unwrap();
    room.write("box", "no longer a folder");
    let report = library.sync(&mut |_| {}).unwrap();
    assert_eq!(names(&report.gone), ["in.txt"]);
}

#[cfg(unix)]
#[test]
fn a_link_leads_nowhere() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven.");
    let secret = room.dir.path().join("secret.txt");
    fs::write(&secret, "Nobody may know this.").unwrap();
    std::os::unix::fs::symlink(&secret, room.path("link.txt")).unwrap();
    std::os::unix::fs::symlink(room.dir.path(), room.path("up")).unwrap();
    room.library.add(&[room.path("")]).unwrap();
    let report = room.sync();
    assert_eq!(
        (names(&report.added), report.warnings.len()),
        (vec!["a.txt"], 2)
    );
    assert_eq!(room.having("nobody").len(), 0);
    // Nor does one in the place of a file that was read.
    fs::remove_file(room.path("a.txt")).unwrap();
    std::os::unix::fs::symlink(&secret, room.path("a.txt")).unwrap();
    assert_eq!(room.sync().gone.len(), 1);
    assert_eq!(room.having("quay").len(), 0);
    // Nor one in the place of a file or folder that was added by itself.
    room.write("alone.txt", "The crane is blue.");
    room.write("box/in.txt", "The lamp is green.");
    let library = Library::new(room.dir.path().join("two.axil"), Box::new(open));
    library
        .add(&[room.path("alone.txt"), room.path("box")])
        .unwrap();
    assert_eq!(library.sync(&mut |_| {}).unwrap().added.len(), 2);
    let elsewhere = room.dir.path().join("elsewhere");
    fs::rename(room.path("box"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, room.path("box")).unwrap();
    fs::remove_file(room.path("alone.txt")).unwrap();
    std::os::unix::fs::symlink(&secret, room.path("alone.txt")).unwrap();
    let report = library.sync(&mut |_| {}).unwrap();
    assert_eq!(
        (report.gone.len(), report.failed.len()),
        (2, 0),
        "{report:?}"
    );
}

/// The sources of the hits, the best first.
fn sources(answers: &Answers) -> Vec<&str> {
    answers.hits.iter().map(|hit| hit.source.as_str()).collect()
}

#[test]
fn every_hit_names_its_source() {
    let room = Room::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/files");
    for name in ["tides.pdf", "sales.xlsx", "budget.pptx", "harbor.docx"] {
        fs::copy(fixtures.join(name), room.path(name)).unwrap();
    }
    let lines: Vec<String> = (1..=70)
        .map(|n| {
            format!(
                "Day {n}: {} boats came in with the tide of the morning.",
                n * 7 + 1000
            )
        })
        .collect();
    room.write("log.txt", &lines.join("\n"));
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    room.embed();

    let water = room.ask("How high was the highest water at Port Elna?");
    let best = &water.hits[0];
    assert_eq!(best.source, "tides.pdf, page 1");
    assert_eq!(
        best.quote.as_deref(),
        Some("The highest water at Port Elna was 6.4 metres on 21 March.")
    );
    assert_eq!((water.documents, water.not_embedded), (5, 0));

    // Two parts of a file that follow each other are one answer.
    let days = room.ask(
        "On which day of the tide came in 1420 boats with the morning, on which day 1427 boats?",
    );
    let best = &days.hits[0];
    assert_eq!(best.source, "log.txt, lines 1-70");
    assert_eq!(best.text.lines().count(), 70);
    assert_eq!(
        best.quote.as_deref(),
        Some("Day 60: 1420 boats came in with the tide of the morning.")
    );
    assert_eq!(
        sources(&days)
            .iter()
            .filter(|s| s.starts_with("log"))
            .count(),
        1
    );

    let only = Question {
        text: "boats",
        limit: 5,
        file: Some("TIDES"),
        bytes: None,
    };
    let embedder = Words::default();
    let hits = room.library.search(&only, Some(&embedder)).unwrap();
    assert_eq!(hits.documents, 1);
    assert!(hits
        .hits
        .iter()
        .all(|hit| hit.source.starts_with("tides.pdf")));
    // Within a file, its words are found however many others have them.
    let hits = room.library.search(&only, None).unwrap();
    assert!(!hits.hits.is_empty());
    assert!(hits
        .hits
        .iter()
        .all(|hit| hit.source.starts_with("tides.pdf")));
    let none = Question {
        file: Some("nowhere"),
        ..only.clone()
    };
    let why = room.library.search(&none, None).unwrap_err().to_string();
    assert!(why.contains("nowhere"), "{why}");
    let short = Question {
        file: None,
        bytes: Some(200),
        ..only
    };
    let hits = room.library.search(&short, Some(&embedder)).unwrap();
    let bytes: usize = hits.hits.iter().map(|hit| hit.text.len()).sum();
    assert!(
        !hits.hits.is_empty() && (bytes <= 200 || hits.hits.len() == 1),
        "{bytes}"
    );
}

#[test]
fn what_was_just_read_can_be_asked_about() {
    let room = Room::new();
    room.write("a.txt", "The quay opens at seven every day.");
    room.write("b.txt", "Boats are painted in spring.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    // Without the model, by its words.
    let question = Question {
        text: "quay?",
        limit: 5,
        file: None,
        bytes: None,
    };
    let found = room.library.search(&question, None).unwrap();
    assert_eq!(sources(&found), ["a.txt, line 1"]);
    assert_eq!(found.not_embedded, 2);
    // With it, the passage gets its vector now.
    let found = room.ask("When does the quay open?");
    assert_eq!(sources(&found), ["a.txt, line 1"]);
    // The words alone would give it 0.1.
    assert!(found.hits[0].score > 0.2, "{found:?}");
    assert_eq!(found.not_embedded, 1);
    assert_eq!(room.embed(), 1);

    // A question of signs alone, and one with what the index has as signs.
    room.ask("???");
    room.ask("id:1 \"AND (quay OR");
    room.ask(&"a long question about boats and quays ".repeat(100));
    room.ask(&"港は毎朝七時に開きます".repeat(100));
    assert!(room.library.search(&question, None).is_ok());
}

/// Takes a text with `seal` in it for closer to every question.
struct Seals;

impl TextEmbedder for Seals {
    fn embed(&self, text: &str) -> axildb::Result<Vec<f32>> {
        let closeness: f32 = if text.contains("seal") { 0.8 } else { 0.7 };
        let mut vector = vec![0.0; WIDTH];
        vector[0] = closeness;
        vector[1] = (1.0 - closeness * closeness).sqrt();
        Ok(vector)
    }

    fn embed_query(&self, _: &str) -> axildb::Result<Vec<f32>> {
        let mut vector = vec![0.0; WIDTH];
        vector[0] = 1.0;
        Ok(vector)
    }
}

#[test]
fn a_passage_behind_the_end_of_the_word_list_loses_little() {
    let room = Room::new();
    // Many more passages with the word than are looked at, all better by it.
    let line = "The tide turns the tide and the tide.\n";
    room.write("tides.txt", &line.repeat(300 * 1500 / line.len()));
    room.write("a.txt", "A seal sleeps on the sand till the tide wakes it.");
    room.library.add(&[room.path("")]).unwrap();
    assert!(room.sync().passages > 250);
    room.library.embed(&Seals, &mut |_| {}).unwrap();
    let question = Question {
        text: "tide",
        limit: 3,
        file: None,
        bytes: None,
    };
    let found = room.library.search(&question, Some(&Seals)).unwrap();
    assert_eq!(sources(&found)[0], "a.txt, line 1", "{found:?}");
}

#[test]
fn many_languages_are_found_by_their_words() {
    let room = Room::new();
    room.write("ja.txt", "港は毎朝七時に開きます。船は春に塗ります。");
    room.write("th.txt", "ท่าเรือเปิดทุกวันเวลาเจ็ดโมงเช้า เรือทาสีในฤดูใบไม้ผลิ");
    room.write("ko.txt", "항구는 매일 아침 일곱 시에 문을 엽니다.");
    room.write("ru.txt", "Порт открывается каждый день в семь утра.");
    room.write("ar.txt", "يفتح الميناء كل يوم في الساعة السابعة صباحًا.");
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    for (question, file) in [
        ("毎朝何時に開きますか", "ja.txt"),
        ("ท่าเรือเปิดกี่โมง", "th.txt"),
        ("항구 아침", "ko.txt"),
        ("ПОРТ", "ru.txt"),
        ("الميناء", "ar.txt"),
    ] {
        let question = Question {
            text: question,
            limit: 1,
            file: None,
            bytes: None,
        };
        let found = room.library.search(&question, None).unwrap();
        assert!(
            sources(&found)[0].starts_with(file),
            "{question:?} {found:?}"
        );
    }
}

fn fixture(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"));
    folder.join("tests/fixtures/files").join(name)
}

/// A room with a scan on page 3 of `tides.pdf` and a map beside the text of
/// page 1 of `pier.pdf`.
fn with_pictures() -> Room {
    let room = Room::new();
    fs::copy(fixture("tides.pdf"), room.path("tides.pdf")).unwrap();
    fs::copy(fixture("pier-map.pdf"), room.path("pier.pdf")).unwrap();
    room.library.add(&[room.path("")]).unwrap();
    assert_eq!(room.sync().warnings.len(), 2);
    room.embed();
    room
}

const LOG: &str = "# Diver's log\n\nThe anchor of the Kormoran lies nine metres deep.\n\n\
                   | Dive | Depth |\n|---|---|\n| First | 9 |\n| Second | 11 |";

impl Room {
    /// The sources of the hits for `text`.
    fn sources(&self, text: &str) -> Vec<String> {
        let hits = self.ask(text).hits.into_iter();
        hits.map(|hit| hit.source).collect()
    }

    fn waiting(&self) -> usize {
        self.library.jobs(None).unwrap().waiting
    }

    /// The id of the next job of `file`.
    fn job(&self, file: &str) -> String {
        let lot = self.library.next_jobs(Some(file), 1).unwrap();
        lot.jobs[0].job.id.clone()
    }
}

#[test]
fn a_picture_waits_until_somebody_read_it() {
    let room = with_pictures();
    let waiting = room.library.jobs(None).unwrap();
    let pages: Vec<&str> = waiting.files.iter().map(|file| &file.pages[..]).collect();
    assert_eq!((waiting.waiting, pages), (2, vec!["page 1", "page 3"]));

    let lot = room.library.next_jobs(None, 5).unwrap();
    assert_eq!((lot.waiting, lot.failed.len()), (2, 0));
    let [map, scan] = &lot.jobs[..] else {
        panic!("{lot:?}")
    };
    assert_eq!(map.job.source, "pier.pdf, page 1");
    assert!(map.job.shows.contains("pictures of a page"));
    assert_eq!(scan.job.source, "tides.pdf, page 3");
    // The whole page is as long as a model takes it, and the map is a part.
    assert_eq!(scan.height, 1568);
    assert!(map.width < 1568 && map.height < 1568, "{map:?}");
    for shown in &lot.jobs {
        let jpeg = fs::read(&shown.picture).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));
    }

    let (id, picture) = (&scan.job.id, &scan.picture);
    let embedder = Words::default();
    let [docs, passages, vectors] = room.counts();
    let stored = room.library.finish_job(id, LOG, true, Some(&embedder));
    let stored = stored.unwrap();
    assert_eq!(stored.source, "tides.pdf, page 3 (picture read by AI)");
    assert_eq!((stored.passages, stored.waiting), (1, 1));
    assert_eq!(room.counts(), [docs, passages + 1, vectors + 1]);
    assert!(!picture.exists());
    let answers = room.ask("Kormoran anchor: nine metres deep?");
    let source = "tides.pdf, page 3 (picture read by AI)";
    assert!(answers.hits[0].source.starts_with(source), "{answers:?}");
    assert!(answers.hits[0].text.contains("Second | 11"));
    // What is in the file as text has no such mark.
    let others = room.sources("the harbour master closed the low quay");
    assert_eq!(others[0], "tides.pdf, page 1");

    let list = room.library.list().unwrap();
    assert_eq!((list[0].warnings.len(), list[1].warnings.len()), (1, 0));
    assert_eq!(room.library.skip_jobs(&[map.job.id.clone()]).unwrap(), 0);
    assert!(room.library.list().unwrap()[0].warnings.is_empty());
    assert!(!map.picture.exists());
    // It is read once: neither comes again.
    assert_eq!((room.sync().unchanged, room.waiting()), (2, 0));
    assert!(room.library.next_jobs(None, 5).unwrap().jobs.is_empty());
}

#[test]
fn what_was_read_stays_while_the_page_looks_the_same() {
    let room = with_pictures();
    let done = |file: &str, text: &str| {
        let id = room.job(file);
        room.library.finish_job(&id, text, false, None).unwrap()
    };
    assert!(done("tides", LOG).source.ends_with("AI, unsure)"));
    done("pier", "Depth at berth two: 7 metres.");
    room.embed();
    let anchor = "Kormoran anchor: nine metres deep?";
    let unsure = "tides.pdf, page 3 (picture read by AI, unsure)";
    assert!(room.sources(anchor)[0].starts_with(unsure));

    // Another file with the same pages: nothing has to be read or embedded
    // again.
    let counts = room.counts();
    fs::copy(fixture("tides-no-printing.pdf"), room.path("tides.pdf")).unwrap();
    let report = room.sync();
    assert_eq!(names(&report.changed), ["tides.pdf"]);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!((room.waiting(), room.counts()), (0, counts));
    assert_eq!(room.embed(), 0);
    assert!(room.sources(anchor)[0].starts_with(unsure));

    // Another name: it is found by that, and what was read stays.
    fs::rename(room.path("tides.pdf"), room.path("log.pdf")).unwrap();
    room.sync();
    assert!(room.sources(anchor)[0].starts_with("log.pdf, page 3 (picture"));
    assert_eq!(room.waiting(), 0);

    // Another page in its place takes the text with it.
    fs::copy(fixture("pier-map.pdf"), room.path("log.pdf")).unwrap();
    room.sync();
    assert_eq!(room.having("Kormoran").len(), 0);
    fs::remove_file(room.path("log.pdf")).unwrap();
    fs::remove_file(room.path("pier.pdf")).unwrap();
    room.sync();
    assert_eq!(room.counts(), [0, 0, 0]);
}

#[test]
fn a_page_can_be_read_again_and_any_page_can_be_asked_for() {
    let room = with_pictures();
    let library = &room.library;
    let id = room.job("tides");
    library
        .finish_job(&id, "Nine metres of chain.", true, None)
        .unwrap();
    let again = library.show_page("tides", 3).unwrap();
    assert_eq!((&again.jobs[0].job.id, again.waiting), (&id, 1));
    library
        .finish_job(&id, "Ten metres of rope.", true, None)
        .unwrap();
    assert_eq!(
        (room.having("chain").len(), room.having("rope").len()),
        (0, 1)
    );

    // Skipped after all: the text goes.
    let counts = room.counts();
    assert_eq!(library.skip_jobs(std::slice::from_ref(&id)).unwrap(), 1);
    assert_eq!(room.having("rope").len(), 0);
    assert_eq!(room.counts()[1], counts[1] - 1);

    // Page 2 has text, and nothing said that it has to be looked at.
    let second = format!("{}2", id.strip_suffix('3').unwrap());
    let early = library.finish_job(&second, "Rust", true, None);
    assert!(early.unwrap_err().to_string().contains("there is no job"));
    let asked = library.show_page("tides", 2).unwrap();
    assert_eq!(asked.jobs[0].job.id, second);
    library
        .finish_job(&second, "Rust at the pump.", true, None)
        .unwrap();
    assert_eq!(room.having("rust").len(), 1);
    assert_eq!(room.waiting(), 1);

    let wrong = |file: &str, page| {
        let shown = library.show_page(file, page);
        shown.map(|lot| lot.failed).map_err(|e| e.to_string())
    };
    assert!(wrong("pdf", 1).unwrap_err().contains("in several paths"));
    // With a wrong id among them, none is skipped and no text goes.
    let both = [second.clone(), "x-1".to_owned()];
    assert!(library.skip_jobs(&both).is_err());
    assert_eq!(room.having("rust").len(), 1);
    fs::write(room.path("old tides.pdf"), "no PDF").unwrap();
    room.sync();
    for file in ["tides.pdf", "papers/tides", "PAPERS\\tides.pdf"] {
        assert_eq!(wrong(file, 3), Ok(Vec::new()), "{file}");
    }
    assert!(wrong("old tides", 1).unwrap_err().contains("can't be read"));
    fs::remove_file(room.path("old tides.pdf")).unwrap();
    room.sync();
    assert!(wrong("sails", 1).unwrap_err().contains("no document"));
    assert!(wrong("tides", 0).unwrap_err().contains("page 1"));
    let none = &wrong("tides", 99).unwrap()[0];
    assert!(none.why.contains("can't be shown") && !none.why.contains("failed"));

    // A page that was read before, and now can't be drawn in time.
    let hasty = Limits {
        time: std::time::Duration::ZERO,
        ..Limits::default()
    };
    let hasty = Library::new(library.path().to_owned(), Box::new(open)).with_limits(hasty);
    let lot = hasty.show_page("tides", 2).unwrap();
    assert_eq!((lot.jobs.len(), lot.failed.len(), lot.waiting), (0, 1, 1));
    let list = library.list().unwrap();
    assert!(list[1].warnings.is_empty(), "{:?}", list[1].warnings);
    // One that waits is not asked for again.
    let lot = hasty.show_page("pier", 1).unwrap();
    assert_eq!((lot.failed.len(), lot.waiting, room.waiting()), (1, 0, 0));
    assert_eq!(library.list().unwrap()[0].warnings.len(), 1);
}

#[test]
fn what_is_no_text_of_a_picture_is_refused() {
    let room = with_pictures();
    let id = room.job("tides");
    let why = |id: &str, text: &str| {
        let done = room.library.finish_job(id, text, true, None);
        done.unwrap_err().to_string()
    };
    assert!(why(&id, " \u{feff}\n").contains("no text"));
    assert!(why(&id, "???? ?? 12 ?????? 7").contains("letters were lost"));
    assert!(why(&id, &"a".repeat(300_000)).contains("more than one page"));
    let doc = id.strip_suffix("-3").unwrap();
    for other in ["", "3", "../../tides-3", "é-1", "-", doc] {
        assert!(why(other, "x").contains("there is no job"), "{other:?}");
    }
    for page in ["-03", "-+3", "-3/../x", "-4"] {
        assert!(why(&format!("{doc}{page}"), "x").contains("there is no job"));
    }
    assert_eq!(room.waiting(), 2);
    // Some of it can't be read, and that is no reason to refuse it.
    let text = "The [?] of the pier: why was it closed?";
    room.library.finish_job(&id, text, true, None).unwrap();

    // A file that is not what was read is not shown.
    fs::write(room.path("pier.pdf"), "other").unwrap();
    let lot = room.library.next_jobs(None, 5).unwrap();
    assert_eq!((lot.jobs.len(), lot.failed.len()), (0, 1));
    assert!(lot.failed[0].why.contains("axil files sync"));
}

/// Make the documents look as if an older version had read them.
fn read_by_an_older_version(room: &Room) {
    let db = open(room.library.path()).unwrap();
    for mut record in db.list("_files_docs").unwrap() {
        record.data["reader"] = 1.into();
        db.replace_internal_batch(&[record]).unwrap();
    }
}

#[test]
fn a_new_version_reads_all_again_and_loses_nothing() {
    let room = with_pictures();
    let id = room.job("tides");
    room.library.finish_job(&id, LOG, true, None).unwrap();
    room.embed();
    let counts = room.counts();
    read_by_an_older_version(&room);
    let report = room.sync();
    assert_eq!((report.unchanged, report.changed.len()), (2, 0));
    assert_eq!((room.waiting(), room.counts()), (1, counts));

    // Moved at the same time.
    read_by_an_older_version(&room);
    fs::create_dir(room.path("old")).unwrap();
    fs::rename(room.path("tides.pdf"), room.path("old/tides.pdf")).unwrap();
    room.sync();
    assert_eq!((room.waiting(), room.counts()), (1, counts));
    let sources = room.sources("Kormoran anchor: nine metres deep?");
    assert!(sources[0].starts_with("tides.pdf, page 3 (picture read by AI)"));
}

/// The same bytes as a PDF and under a name that promises another kind are two
/// documents, each with its own pages.
#[test]
fn what_was_read_goes_to_its_own_document() {
    let room = with_pictures();
    fs::copy(fixture("tides.pdf"), room.path("a.docx")).unwrap();
    room.sync();
    assert_eq!(room.waiting(), 3);
    let (word, pdf) = (room.job("a.docx"), room.job("tides.pdf"));
    assert_ne!(word, pdf);
    let done = room
        .library
        .finish_job(&pdf, "Nine metres of chain.", true, None);
    assert!(done.unwrap().source.starts_with("tides.pdf, page 3"));
    let done = room
        .library
        .finish_job(&word, "Ten metres of rope.", true, None);
    let done = done.unwrap();
    assert_eq!((&done.source[..6], done.waiting), ("a.docx", 1));

    let both = |room: &Room| {
        let mut both = [room.sources("chain"), room.sources("rope")];
        both.iter_mut().for_each(|sources| sources.truncate(1));
        both.concat()
    };
    let read = [
        "tides.pdf, page 3 (picture read by AI)",
        "a.docx, page 3 (picture read by AI)",
    ];
    assert_eq!(both(&room), read);
    read_by_an_older_version(&room);
    room.sync();
    assert_eq!(
        (both(&room), room.waiting()),
        (read.map(str::to_owned).to_vec(), 1)
    );

    // The other becomes what one is that nobody has read, in each order.
    fs::copy(fixture("tides-no-printing.pdf"), room.path("a.docx")).unwrap();
    room.sync();
    fs::copy(fixture("tides-no-printing.pdf"), room.path("tides.pdf")).unwrap();
    room.sync();
    assert_eq!(
        (both(&room), room.waiting()),
        (read.map(str::to_owned).to_vec(), 1)
    );
}

/// An agent stores a text while a run has read the changed file already, and
/// not stored it.
#[test]
fn what_is_read_during_a_run_is_not_lost() {
    let room = with_pictures();
    let id = room.job("tides");
    fs::copy(fixture("tides-no-printing.pdf"), room.path("tides.pdf")).unwrap();
    let mut is_done = false;
    let mut meanwhile = |_: axildb::files::Progress| {
        if !std::mem::replace(&mut is_done, true) {
            room.library.finish_job(&id, LOG, true, None).unwrap();
        }
    };
    let report = room.library.sync(&mut meanwhile).unwrap();
    assert!(is_done);
    assert_eq!(names(&report.changed), ["tides.pdf"]);
    assert_eq!((room.waiting(), room.having("Kormoran").len()), (1, 1));
}

/// A file is replaced by a copy of another document, whose pictures nobody has
/// read.
#[test]
fn a_copy_of_an_unread_document_takes_no_text_away() {
    for draft in ["a draft.pdf", "z draft.pdf"] {
        let room = with_pictures();
        fs::copy(fixture("tides-no-printing.pdf"), room.path(draft)).unwrap();
        room.sync();
        room.embed();
        let id = room.job("tides.pdf");
        assert_eq!(room.waiting(), 3);
        room.library.finish_job(&id, LOG, true, None).unwrap();
        room.embed();
        fs::copy(room.path(draft), room.path("tides.pdf")).unwrap();
        let report = room.sync();
        assert_eq!(names(&report.changed), ["tides.pdf"]);
        assert_eq!((report.unchanged, report.gone.len()), (2, 0));
        // It is one document with two files now, and its picture is read.
        assert_eq!((room.waiting(), room.having("Kormoran").len()), (1, 1));
        assert_eq!((room.counts()[0], room.embed()), (2, 0));
        let list = room.library.list().unwrap();
        assert_eq!(list.iter().map(|doc| doc.files.len()).sum::<usize>(), 3);
        assert_eq!(room.sync().unchanged, 3);
        // The other way round nothing is lost either.
        fs::copy(fixture("tides.pdf"), room.path("new.pdf")).unwrap();
        room.sync();
        assert_eq!((room.waiting(), room.having("Kormoran").len()), (2, 1));
    }
}

/// The files of a run come in no order, and all of these are one document in
/// the end, with what was read in one of them.
#[test]
fn files_that_become_one_document_at_once_are_one() {
    let room = with_pictures();
    let draft = fixture("tides-no-printing.pdf");
    fs::copy(&draft, room.path("draft.pdf")).unwrap();
    // More than a run has threads, and all before `tides.pdf`: one of them is
    // stored first for sure, and makes a document nobody has read again.
    let piers = (1..=7).map(|n| format!("pier {n}.pdf"));
    let piers: Vec<String> = piers.collect();
    for pier in &piers {
        fs::copy(room.path("pier.pdf"), room.path(pier)).unwrap();
    }
    room.sync();
    for (file, text) in [("tides.pdf", LOG), ("pier", "Moorings for nine.")] {
        let id = room.job(file);
        room.library.finish_job(&id, text, true, None).unwrap();
    }
    room.embed();
    let others = ["tides.pdf", "pier.pdf", "a copy.pdf", "z copy.pdf"];
    for file in others.into_iter().chain(piers.iter().map(|pier| &pier[..])) {
        fs::copy(&draft, room.path(file)).unwrap();
    }
    let begun = Instant::now();
    let report = room.sync();
    let is_stored_at_once = begun.elapsed() < Duration::from_secs(10);
    let mut changed = piers.clone();
    changed.extend(["pier.pdf".into(), "tides.pdf".into()]);
    assert_eq!(names(&report.changed), changed);
    assert_eq!(names(&report.copies), ["a copy.pdf", "z copy.pdf"]);
    let list = room.library.list().unwrap();
    assert_eq!((list.len(), list[0].files.len()), (1, 12), "{list:?}");
    assert_eq!((room.waiting(), room.having("Kormoran").len()), (0, 1));
    // No passage is there twice, and no vector is left of one that is gone.
    let [docs, passages, vectors] = room.counts();
    assert_eq!((docs, passages, room.embed()), (1, vectors, 0));
    // Nor does the report tell of what was replaced before it was stored. A
    // slow run stores some of it on the way.
    if is_stored_at_once {
        assert_eq!((report.passages, report.warnings.len()), (passages, 0));
    }
    assert_eq!(room.sync().unchanged, 12);
}

/// An update was stopped when it had read a copy and not the file itself, and
/// then somebody read a picture of that one.
#[test]
fn what_was_read_before_an_update_is_kept_beside_a_newer_copy() {
    let room = with_pictures();
    let docs = || {
        let db = open(room.library.path()).unwrap();
        db.list("_files_docs").unwrap()
    };
    fs::copy(room.path("tides.pdf"), room.path("copy.pdf")).unwrap();
    let is_tides = |record: &Record| record.data["name"] == "tides.pdf";
    let mut copy = docs().into_iter().find(is_tides).unwrap();
    copy.id = RecordId::new();
    copy.data["name"] = "copy.pdf".into();
    let path = copy.data["files"][0]["path"].as_str().unwrap();
    copy.data["files"][0]["path"] = path.replace("tides.pdf", "copy.pdf").into();
    copy.data["passages"] = serde_json::json!([]);
    let id = room.job("tides.pdf");
    room.library.finish_job(&id, LOG, true, None).unwrap();
    read_by_an_older_version(&room);
    let db = open(room.library.path()).unwrap();
    db.replace_internal_batch(&[copy]).unwrap();
    drop(db);
    assert_eq!((docs().len(), room.waiting()), (3, 2));

    let report = room.sync();
    assert_eq!((report.unchanged, report.changed.len()), (3, 0));
    assert_eq!((docs().len(), room.waiting()), (2, 1));
    assert_eq!(room.having("Kormoran").len(), 1);
}

#[test]
fn a_page_is_asked_for_by_the_whole_path_if_need_be() {
    let room = with_pictures();
    // Its path has that of the other file in it.
    room.write("tides.pdf.md", "Notes on the tides.");
    fs::create_dir(room.path("papers")).unwrap();
    fs::copy(
        fixture("tides-no-printing.pdf"),
        room.path("papers/tides.pdf"),
    )
    .unwrap();
    room.sync();
    let shown = |file: &str| {
        let lot = room.library.show_page(file, 3).map_err(|e| e.to_string());
        lot.map(|lot| lot.jobs[0].job.path.clone())
    };
    assert!(shown("tides.pdf").unwrap_err().contains("in several paths"));
    let paths = room
        .library
        .list()
        .unwrap()
        .into_iter()
        .flat_map(|doc| doc.files);
    for path in paths.filter(|path| path.ends_with("tides.pdf")) {
        assert_eq!(shown(&path).unwrap(), path);
    }
}

#[test]
fn only_what_is_new_in_a_changed_file_is_embedded() {
    let room = Room::new();
    let pages = |last: &str| {
        let page = |n| {
            format!(
                "# Part {n}\n\n{}\n\n",
                format!("Boat {n} sails. ").repeat(60)
            )
        };
        (1..=5).map(page).collect::<String>() + last
    };
    room.write("a.md", &pages("# End\n\nThe quay opens at seven."));
    room.library.add(&[room.path("")]).unwrap();
    room.sync();
    let all = room.embed();
    assert!(all > 4);
    room.write("a.md", &pages("# End\n\nThe quay is closed for good."));
    assert_eq!(room.sync().changed.len(), 1);
    assert_eq!(room.embed(), 1);
    assert_eq!(room.counts(), [1, all, all]);
}
