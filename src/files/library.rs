//! The documents a person has added: what was read of which file, and keeping
//! that true while files are changed, moved and deleted.
//!
//! They are in a database of their own, beside the memory. Reading a folder
//! takes minutes and only one process at a time can have a database open, so a
//! [`Library`] opens it for each step anew: between two of them others can
//! search it.
//!
//! A document is known by its content, not by where it is. A file that was
//! moved, or lies in two folders, is read once.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::jobs::{self, Page};
use super::{pdf, words, FileKind, Limits, Passage, Place, ReadError};
use crate::plugin::TextEmbedder;
use crate::{Axil, AxilError, Record, RecordId, Result};

/// Folders and files the person named.
const SOURCES: &str = "_files_sources";
pub(super) const DOCS: &str = "_files_docs";
const PASSAGES: &str = "_files_passages";

/// What the word index calls the text of a passage.
pub(super) const FIELD: &str = "text";

/// Raised when a file would be read or cut differently: what an older version
/// stored is then read again.
const READER: u32 = 2;

/// How long to wait for another process to finish its step.
const PATIENCE: Duration = Duration::from_secs(60);

/// What is read is stored after this many passages or this long, whichever
/// comes first: so much is lost at most when the program is stopped.
const STEP_PASSAGES: usize = 2000;
const STEP_TIME: Duration = Duration::from_secs(10);

const CHANGED: &str = "it was changed while it was read";

/// Folders whose content is no one's document.
const NOT_LOOKED_INTO: &[&str] = &[
    "node_modules",
    "__MACOSX",
    "$RECYCLE.BIN",
    "System Volume Information",
];

/// Opens the database at a path, with its engines.
pub type Opener = Box<dyn Fn(&Path) -> Result<Axil> + Send + Sync>;

/// The documents a person has added.
pub struct Library {
    path: PathBuf,
    opener: Opener,
    pub(super) limits: Limits,
}

/// A folder or file that belongs to the library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Source {
    path: String,
}

/// What is known of one content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Doc {
    pub(super) hash: String,
    reader: u32,
    /// The file name its passages are embedded with.
    pub(super) name: String,
    pub(super) kind: Option<FileKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    /// The pages that have to be looked at, and what became of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pages: Vec<Page>,
    /// Why nothing of it could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
    /// The files with this content. Without any, it is about to be deleted.
    pub(super) files: Vec<Copy>,
    pub(super) passages: Vec<RecordId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Copy {
    pub(super) path: String,
    bytes: u64,
    /// Nanoseconds since 1970.
    modified: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Stored {
    pub(super) doc: RecordId,
    pub(super) n: usize,
    /// How sure the one was who read this from a picture. `None` is text that
    /// is in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) is_sure: Option<bool>,
    #[serde(flatten)]
    pub(super) passage: Passage,
}

/// What [`Library::sync`] found and did.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Report {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    /// Files that were in another place before.
    pub moved: Vec<String>,
    /// Files with the same content as another. It is found once, with either.
    pub copies: Vec<String>,
    /// Files that are no longer there.
    pub gone: Vec<String>,
    pub unchanged: usize,
    pub failed: Vec<Failure>,
    /// What was read only in part, and folders that couldn't be looked into.
    pub warnings: Vec<Failure>,
    /// Files of kinds that can't be read, by their ending.
    pub other_kinds: BTreeMap<String, usize>,
    /// Passages stored for the added and changed files.
    pub passages: usize,
}

/// A file or folder, and what is wrong with it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Failure {
    pub path: String,
    pub why: String,
}

/// How far a long step is.
#[derive(Debug, Clone, Copy)]
pub enum Progress<'a> {
    Reading {
        done: usize,
        of: usize,
        /// The file that was read last.
        path: &'a str,
    },
    Embedding {
        done: usize,
        of: usize,
    },
}

/// A document of the library, for a list of them.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// Its files: more than one where copies lie about.
    pub files: Vec<String>,
    pub kind: Option<FileKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub passages: usize,
    /// Passages that can be found by their meaning so far. All are found by
    /// their words.
    pub embedded: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A file found in a source.
#[derive(Debug, Clone, PartialEq)]
struct Found {
    bytes: u64,
    modified: i64,
}

/// What became of a file that had to be looked at.
struct Change {
    file: Copy,
    hash: String,
    what: What,
}

enum What {
    /// Its content is known.
    Known,
    Read(Read),
    /// Nothing can be read of it, today or tomorrow.
    Failed(String),
    /// It couldn't be read now, as when another program has it open.
    NotNow(String),
}

struct Read {
    document: super::Document,
    passages: Vec<Passage>,
    unread: Vec<pdf::Unread>,
    /// How the pages in `unread` look, by their number. Only of a file that
    /// was another before, with pages somebody has looked at.
    looks: Option<HashMap<u32, String>>,
}

impl Library {
    /// The library in the database at `path`, which is made when something is
    /// added.
    pub fn new(path: PathBuf, opener: Opener) -> Self {
        Self {
            path,
            opener,
            limits: Limits::default(),
        }
    }

    /// The same library, reading files within `limits`.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The database the library is in.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether anything was ever added.
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    pub(super) fn open(&self) -> Result<Axil> {
        let begun = Instant::now();
        loop {
            match (self.opener)(&self.path) {
                Err(e) if e.is_busy() && begun.elapsed() < PATIENCE => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }

    /// Let files and folders belong to the library. [`Library::sync`] reads
    /// them.
    pub fn add(&self, paths: &[PathBuf]) -> Result<()> {
        let mut new = Vec::new();
        for path in paths {
            let shown = path.display();
            let full = std::fs::canonicalize(path)
                .map_err(|e| AxilError::plugin(format!("{shown} can't be added: {e}")))?;
            if full.is_file() && FileKind::of(&full).is_none() {
                return Err(AxilError::plugin(format!(
                    "{shown} can't be added: {}",
                    ReadError::UnknownKind(ending(&full))
                )));
            }
            let full = without_prefix(&full)
                .ok_or_else(|| AxilError::plugin(format!("{shown} has no Unicode name")))?;
            new.push(full);
        }
        let db = self.open()?;
        let mut known = rows::<Source>(&db, SOURCES)?;
        let (mut stored, mut dropped) = (Vec::new(), Vec::new());
        for path in new {
            if known.iter().any(|(_, s)| covers(&s.path, &path)) {
                continue;
            }
            // A folder takes in what was added of it before.
            let within = |(_, s): &(RecordId, Source)| covers(&path, &s.path);
            dropped.extend(known.iter().filter(|s| within(s)).map(|(id, _)| id.clone()));
            known.retain(|s| !within(s));
            let source = Source { path };
            let record = Record::new(SOURCES, serde_json::to_value(&source)?);
            known.push((record.id.clone(), source));
            stored.push(record);
        }
        stored.retain(|record| !dropped.contains(&record.id));
        if !stored.is_empty() {
            db.replace_internal_batch(&stored)?;
        }
        db.delete_internal_batch(&dropped)?;
        Ok(())
    }

    /// Let a file or folder that was added no longer belong to the library,
    /// and forget what was read of it. The file itself stays. Returns how many
    /// files were forgotten.
    pub fn remove(&self, path: &Path) -> Result<usize> {
        let full = full_path(path).and_then(|p| without_prefix(&p));
        let full = full.unwrap_or_default();
        let db = self.open()?;
        let sources = rows::<Source>(&db, SOURCES)?;
        // A folder above what was added is most likely a slip.
        let was_added = sources.iter().any(|(_, source)| source.path == full);
        let (gone, kept): (Vec<_>, Vec<_>) = sources
            .into_iter()
            .partition(|(_, source)| was_added && covers(&full, &source.path));
        if gone.is_empty() {
            let within = kept.iter().find(|(_, s)| covers(&s.path, &full));
            return Err(AxilError::plugin(match within {
                Some((_, source)) => format!(
                    "{} was added with {}: remove that, or move the file elsewhere",
                    path.display(),
                    source.path
                ),
                None => format!("{} was not added", path.display()),
            }));
        }
        let ids: Vec<RecordId> = gone.into_iter().map(|(id, _)| id).collect();
        db.delete_internal_batch(&ids)?;
        let mut shelf = Shelf::of(&db)?;
        let paths: Vec<String> = shelf.by_path.keys().cloned().collect();
        let left: HashSet<String> = paths
            .into_iter()
            .filter(|p| !kept.iter().any(|(_, s)| covers(&s.path, p)))
            .collect();
        left.iter().for_each(|path| shelf.take(path));
        shelf.store(&db)?;
        Ok(left.len())
    }

    /// Read what is new or changed in the files that were added, and forget
    /// those that are gone.
    ///
    /// What is stored can be found by its words at once, and by its meaning
    /// after [`Library::embed`]. A run that is stopped goes on with the next.
    pub fn sync(&self, progress: &mut dyn FnMut(Progress)) -> Result<Report> {
        let mut report = Report::default();
        let (sources, shelf) = {
            let db = self.open()?;
            tidy_up(&db)?;
            (rows::<Source>(&db, SOURCES)?, Shelf::of(&db)?)
        };
        let sources: Vec<String> = sources.into_iter().map(|(_, s)| s.path).collect();
        let found = look_through(&sources, &mut report);
        let gone: HashSet<String> = shelf
            .by_path
            .keys()
            .filter(|path| !found.contains_key(*path) && is_gone(path, &sources))
            .cloned()
            .collect();

        let mut work = Vec::new();
        for (path, now) in found {
            let is_known = shelf.file(&path).is_some_and(|(doc, file)| {
                doc.reader == READER && file.bytes == now.bytes && file.modified == now.modified
            });
            match is_known {
                true => report.unchanged += 1,
                false => work.push(Copy {
                    path,
                    bytes: now.bytes,
                    modified: now.modified,
                }),
            }
        }

        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2);
        let threads = threads.clamp(1, 6).min(work.len());
        let (send, receive) = std::sync::mpsc::sync_channel::<Change>(threads);
        std::thread::scope(|scope| {
            // Moved in: with the receiver gone after an error, senders stop.
            let receive = receive;
            for _ in 0..threads {
                let (send, next, work, shelf) = (send.clone(), &next, &work, &shelf);
                scope.spawn(move || {
                    while let Some(file) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if send.send(self.look_at(file, shelf)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(send);
            let (mut batch, mut passages, mut again) = (Vec::new(), 0, Vec::new());
            let mut begun = Instant::now();
            for (done, change) in (1..).zip(&receive) {
                progress(Progress::Reading {
                    done,
                    of: work.len(),
                    path: &change.file.path,
                });
                if let What::Read(read) = &change.what {
                    passages += read.passages.len();
                }
                batch.push(change);
                if passages >= STEP_PASSAGES || begun.elapsed() >= STEP_TIME {
                    let batch = std::mem::take(&mut batch);
                    again.extend(self.store(batch, &gone, false, &mut report)?);
                    (passages, begun) = (0, Instant::now());
                }
            }
            if !batch.is_empty() {
                again.extend(self.store(batch, &gone, false, &mut report)?);
            }
            if !again.is_empty() {
                let shelf = Shelf::of(&self.open()?)?;
                let again = again.iter().map(|file| self.look_at(file, &shelf));
                // What another process takes away now is for the next run.
                self.store(again.collect(), &gone, false, &mut report)?;
            }
            // What is gone goes last: till then a moved file is known by it.
            if !gone.is_empty() {
                self.store(Vec::new(), &gone, true, &mut report)?;
            }
            Ok::<_, AxilError>(())
        })?;
        for list in [
            &mut report.added,
            &mut report.changed,
            &mut report.moved,
            &mut report.copies,
            &mut report.gone,
        ] {
            list.sort_unstable();
        }
        report.failed.sort_by(|a, b| a.path.cmp(&b.path));
        report.warnings.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(report)
    }

    /// Read one file, if its content isn't known.
    fn look_at(&self, file: &Copy, shelf: &Shelf) -> Change {
        let path = Path::new(&file.path);
        let change = |hash: String, what| Change {
            file: file.clone(),
            hash,
            what,
        };
        if file.bytes > self.limits.file_bytes {
            let error = ReadError::TooBig {
                bytes: file.bytes,
                limit: self.limits.file_bytes,
            };
            return change(String::new(), What::Failed(error.to_string()));
        }
        let hash = match hash_of(path) {
            Ok(hash) => hash,
            Err(e) => return change(String::new(), What::NotNow(e.to_string())),
        };
        let known = shelf.with_content(&hash, &file.path);
        let before = shelf.by_path.get(&file.path).copied();
        if known.is_some() && !shelf.lacks_what(known, before) {
            return change(hash, What::Known);
        }
        let read = super::read_what_can_be(path, &self.limits).map(|(document, unread)| Read {
            passages: document.passages(),
            document,
            looks: match shelf.file(&file.path) {
                Some((before, _)) if before.hash != hash && before.was_looked_at() => {
                    Some(jobs::looks(path, &unread, &self.limits))
                }
                _ => None,
            },
            unread,
        });
        if !file.is_as_it_was() {
            return change(hash, What::NotNow(CHANGED.into()));
        }
        match read {
            Ok(read) => change(hash, What::Read(read)),
            Err(ReadError::Io(e)) => change(hash, What::NotNow(e.to_string())),
            Err(e) => change(hash, What::Failed(e.to_string())),
        }
    }

    /// Store what was read, all of it or nothing. Returns the files that have
    /// to be read after all: the document they had the content of has changed
    /// before they came to it.
    fn store(
        &self,
        batch: Vec<Change>,
        gone: &HashSet<String>,
        is_last: bool,
        report: &mut Report,
    ) -> Result<Vec<Copy>> {
        let db = self.open()?;
        let sources = rows::<Source>(&db, SOURCES)?;
        let sources: Vec<String> = sources.into_iter().map(|(_, s)| s.path).collect();
        let mut shelf = Shelf::of(&db)?;
        let stored_before = shelf.docs.len();
        let (mut new, mut again) = (Vec::new(), Vec::new());
        let mut vectors: Vec<(RecordId, Vec<f32>)> = Vec::new();
        for Change { file, hash, what } in batch {
            let path = file.path.clone();
            if let What::NotNow(why) = what {
                // What was read of it before stays till it can be read again.
                report.failed.push(Failure { path, why });
                continue;
            }
            // It can be changed or deleted since it was read, and another run
            // can have seen that already.
            if !file.is_as_it_was() {
                let is_seen = shelf
                    .file(&path)
                    .is_some_and(|(_, known)| known.is_as_it_was());
                if !is_seen && Path::new(&path).exists() {
                    let why = CHANGED.into();
                    report.failed.push(Failure { path, why });
                }
                continue;
            }
            if !sources.iter().any(|source| covers(source, &path)) {
                continue;
            }
            let mut known = shelf.with_content(&hash, &path);
            if known.is_none() && matches!(what, What::Known) {
                again.push(file);
                continue;
            }
            let before = shelf.by_path.get(&path).copied();
            let is_new = before.is_none();
            let is_touched = before.is_some_and(|at| shelf.docs[at].1.hash == hash);
            // What somebody has read of the file as it was is kept, if the page
            // is still there: in the same content it is, in another one the
            // looks of the pages say so. Somebody can have read it since this
            // run began, and then the file has to be read for that.
            let can_carry = matches!(&what, What::Read(read) if is_touched || read.looks.is_some());
            let is_readable = !matches!(what, What::Failed(_));
            if is_readable && !can_carry && shelf.lacks_what(known, before) {
                again.push(file);
                continue;
            }
            // The document that has this content already, and nothing that was
            // read in its pictures, makes room for one that has.
            let replaced = known.take_if(|at| can_carry && shelf.lacks_what(Some(*at), before));
            shelf.take(&path);
            if let Some(at) = known {
                let others = &shelf.docs[at].1.files;
                let is_moved = others.iter().any(|other| gone.contains(&other.path));
                shelf.put(at, file);
                let doc = &shelf.docs[at].1;
                if let Some(why) = doc.error.clone() {
                    report.failed.push(Failure { path, why });
                } else if is_touched {
                    report.unchanged += 1;
                } else if is_new {
                    match is_moved {
                        true => report.moved.push(path),
                        false => report.copies.push(path),
                    }
                } else {
                    report.changed.push(path);
                }
                continue;
            }
            let mut doc = Doc {
                hash,
                reader: READER,
                name: name_of(&path).to_owned(),
                kind: FileKind::of(Path::new(&path)),
                title: None,
                warnings: Vec::new(),
                pages: Vec::new(),
                error: None,
                files: vec![file],
                passages: Vec::new(),
            };
            let id = RecordId::new();
            match what {
                What::Known | What::NotNow(_) => unreachable!("done with above"),
                What::Failed(why) => {
                    doc.error = Some(why.clone());
                    report.failed.push(Failure { path, why });
                }
                What::Read(read) => {
                    doc.kind = Some(read.document.kind);
                    doc.title = read.document.title;
                    doc.warnings = read.document.warnings;
                    doc.pages = read.unread.into_iter().map(Page::new).collect();
                    let passages = read.passages.into_iter().enumerate();
                    let mut all: Vec<Stored> = passages
                        .map(|(n, passage)| Stored {
                            doc: id.clone(),
                            n,
                            is_sure: None,
                            passage,
                        })
                        .collect();
                    let mut embedded = HashMap::new();
                    if let Some(at) = replaced {
                        doc.files.append(&mut shelf.clear(at));
                        let (_, old) = &shelf.docs[at];
                        for (part, stored) in parts_of(&db, old)? {
                            embedded.insert(with_context(&old.name, &stored.passage), part);
                        }
                    }
                    let old = match replaced {
                        Some(_) => before,
                        None => shelf.forerunner(before, &doc.hash, &path),
                    };
                    if let Some(at) = old {
                        let (_, old) = &shelf.docs[at];
                        let old_parts = parts_of(&db, old)?;
                        let same = jobs::carry(old, &mut doc, &read.looks.unwrap_or_default());
                        all.extend(jobs::carried(&old_parts, &same, &id));
                        for (part, stored) in old_parts {
                            embedded.insert(with_context(&old.name, &stored.passage), part);
                        }
                    }
                    for stored in all {
                        let (record, words) = stored.record(&doc.name)?;
                        // A passage that stayed as it was keeps its vector.
                        let own = embedded.get(&with_context(&doc.name, &stored.passage));
                        if let Some(vector) = own.map(|own| db.get_vector(own)).transpose()? {
                            vectors.extend(vector.map(|vector| (record.id.clone(), vector)));
                        }
                        doc.passages.push(record.id.clone());
                        new.push((record, words));
                    }
                    match is_new {
                        true => report.added.push(path),
                        false if is_touched => report.unchanged += 1,
                        false => report.changed.push(path),
                    }
                }
            }
            shelf.insert(id, doc);
        }
        if is_last {
            let moved: HashSet<&String> = report.moved.iter().collect();
            // For each document, how many of its files are where one is gone.
            let mut moves: HashMap<usize, usize> = HashMap::new();
            // Some can be back since the run began.
            let gone = gone.iter().filter(|path| is_gone(path, &sources));
            for path in gone.collect::<BTreeSet<_>>() {
                let Some(at) = shelf.by_path.get(path).copied() else {
                    continue;
                };
                let left = moves.entry(at).or_insert_with(|| {
                    let files = shelf.docs[at].1.files.iter();
                    files.filter(|file| moved.contains(&file.path)).count()
                });
                match left.checked_sub(1) {
                    Some(less) => *left = less,
                    None => report.gone.push(path.clone()),
                }
                shelf.take(path);
            }
        }

        // A document made above can have made room for another one since.
        let without = shelf.docs.iter().filter(|(_, doc)| doc.files.is_empty());
        let dead: HashSet<&RecordId> = without.flat_map(|(_, doc)| &doc.passages).collect();
        new.retain(|(record, _)| !dead.contains(&record.id));
        vectors.retain(|(id, _)| !dead.contains(id));
        report.passages += new.len();
        for (_, doc) in &shelf.docs[stored_before..] {
            // The first file is the one it was read from.
            if let Some(file) = doc.files.first() {
                report.warnings.extend(doc.warnings().map(|why| Failure {
                    path: file.path.clone(),
                    why,
                }));
            }
        }

        // Words first: stopped here, the index has words of passages that are
        // nowhere, which no search returns. The other way round it would lack
        // some for good.
        let entries: Vec<(&RecordId, &str)> = new.iter().map(|(r, w)| (&r.id, &w[..])).collect();
        db.index_text_batch(FIELD, &entries)?;
        shelf.new = new.into_iter().map(|(record, _)| record).collect();
        shelf.store(&db)?;
        add_vectors(&db, &vectors)?;
        Ok(again)
    }

    /// Give the passages that have none their vector, by which they are found
    /// by their meaning. Returns how many got one.
    ///
    /// This is the slow part, some passages a second. A run that is stopped
    /// goes on with the next.
    pub fn embed(
        &self,
        embedder: &dyn TextEmbedder,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<usize> {
        let mut done = 0;
        // Each is tried once in a run, whatever comes of it.
        let mut tried: HashSet<RecordId> = HashSet::new();
        let mut is_working = false;
        loop {
            let (texts, open) = waiting(&self.open()?, STEP_PASSAGES, &tried)?;
            if texts.is_empty() {
                return Ok(done);
            }
            let of = done + open;
            let mut ready = Vec::new();
            let mut begun = Instant::now();
            for (id, text) in texts {
                tried.insert(id.clone());
                match embedder.embed(&text) {
                    Ok(vector) => {
                        is_working = true;
                        ready.push((id, vector));
                    }
                    // One text the model can't take is no reason to stop; a
                    // model that takes none is.
                    Err(e) if !is_working => {
                        embedder.embed("a").map_err(|_| e)?;
                        is_working = true;
                    }
                    Err(_) => {}
                }
                if begun.elapsed() >= STEP_TIME {
                    done += self.store_vectors(std::mem::take(&mut ready))?;
                    begun = Instant::now();
                }
                progress(Progress::Embedding {
                    done: done + ready.len(),
                    of,
                });
            }
            done += self.store_vectors(ready)?;
        }
    }

    pub(super) fn store_vectors(&self, mut ready: Vec<(RecordId, Vec<f32>)>) -> Result<usize> {
        if ready.is_empty() {
            return Ok(0);
        }
        let db = self.open()?;
        // Its file can have changed since.
        let is_there = ready.iter().map(|(id, _)| Ok(db.get(id)?.is_some()));
        let mut is_there = is_there.collect::<Result<Vec<bool>>>()?.into_iter();
        ready.retain(|_| is_there.next() == Some(true));
        add_vectors(&db, &ready)?;
        Ok(ready.len())
    }

    /// The folders and files that were added.
    pub fn sources(&self) -> Result<Vec<String>> {
        let sources = rows::<Source>(&self.open()?, SOURCES)?;
        let mut paths: Vec<String> = sources.into_iter().map(|(_, s)| s.path).collect();
        paths.sort_unstable();
        Ok(paths)
    }

    /// The files with `part` in their path, in whatever case: one of each
    /// document, however many copies there are.
    pub fn files_with(&self, part: &str) -> Result<Vec<PathBuf>> {
        let part = plain(part);
        let docs = rows::<Doc>(&self.open()?, DOCS)?.into_iter();
        let files = docs.filter_map(|(_, doc)| {
            let mut paths = doc.files.into_iter().map(|file| file.path);
            paths.find(|path| plain(path).contains(&part))
        });
        let mut files: Vec<PathBuf> = files.map(PathBuf::from).collect();
        files.sort_unstable();
        Ok(files)
    }

    /// The documents, by their first file.
    pub fn list(&self) -> Result<Vec<Entry>> {
        let db = self.open()?;
        let docs = rows::<Doc>(&db, DOCS)?;
        let mut list: Vec<Entry> = docs
            .into_iter()
            .filter(|(_, doc)| !doc.files.is_empty())
            .map(|(_, doc)| {
                let warnings = doc.warnings().collect();
                let mut files: Vec<String> = doc.files.into_iter().map(|f| f.path).collect();
                files.sort_unstable();
                Entry {
                    files,
                    kind: doc.kind,
                    title: doc.title,
                    passages: doc.passages.len(),
                    embedded: doc.passages.iter().filter(|p| db.has_embedding(p)).count(),
                    warnings,
                    error: doc.error,
                }
            })
            .collect();
        list.sort_by(|a, b| a.files.cmp(&b.files));
        Ok(list)
    }
}

impl Stored {
    /// The record of the passage, and the words it is found by in a file
    /// called `name`.
    pub(super) fn record(&self, name: &str) -> Result<(Record, String)> {
        let mut words = words::of(&with_context(name, &self.passage));
        words.push(' ');
        words.push_str(&mark(&self.doc));
        Ok((Record::new(PASSAGES, serde_json::to_value(self)?), words))
    }
}

impl Copy {
    /// Whether the file is as it was when it was looked at.
    pub(super) fn is_as_it_was(&self) -> bool {
        // A link in its place would lead elsewhere.
        std::fs::symlink_metadata(&self.path).is_ok_and(|meta| {
            let now = Found::of(&meta);
            meta.is_file() && now.bytes == self.bytes && now.modified == self.modified
        })
    }
}

impl Doc {
    /// Whether one of its files has the name its passages are found by.
    fn has_its_name(&self) -> bool {
        let mut names = self.files.iter().map(|file| name_of(&file.path));
        names.any(|name| name == self.name)
    }

    /// What of it is not known, for a person.
    fn warnings(&self) -> impl Iterator<Item = String> {
        let open = self.pages.iter().filter(|page| !page.is_done());
        let open: Vec<&pdf::Unread> = open.map(|page| &page.unread).collect();
        let open = pdf::warnings(open.iter().copied());
        self.warnings.clone().into_iter().chain(open)
    }

    fn was_looked_at(&self) -> bool {
        self.pages.iter().any(Page::is_done)
    }
}

/// The documents of the library, while they are changed.
pub(super) struct Shelf {
    pub(super) docs: Vec<(RecordId, Doc)>,
    by_path: HashMap<String, usize>,
    by_hash: HashMap<String, Vec<usize>>,
    changed: HashSet<usize>,
    /// New passages.
    pub(super) new: Vec<Record>,
}

impl Shelf {
    pub(super) fn of(db: &Axil) -> Result<Self> {
        let mut shelf = Self {
            docs: Vec::new(),
            by_path: HashMap::new(),
            by_hash: HashMap::new(),
            changed: HashSet::new(),
            new: Vec::new(),
        };
        for (id, doc) in rows::<Doc>(db, DOCS)? {
            shelf.insert(id, doc);
        }
        shelf.changed.clear();
        Ok(shelf)
    }

    fn insert(&mut self, id: RecordId, doc: Doc) {
        let at = self.docs.len();
        for file in &doc.files {
            self.by_path.insert(file.path.clone(), at);
        }
        // One without a file is left from a run that was stopped, and goes.
        if !doc.files.is_empty() {
            self.by_hash.entry(doc.hash.clone()).or_default().push(at);
        }
        self.docs.push((id, doc));
        self.changed.insert(at);
    }

    fn file(&self, path: &str) -> Option<(&Doc, &Copy)> {
        let doc = &self.docs[*self.by_path.get(path)?].1;
        Some((doc, doc.files.iter().find(|file| file.path == path)?))
    }

    /// The document with this content that the file at `path` can share: one
    /// that was read as the same kind of file.
    fn with_content(&self, hash: &str, path: &str) -> Option<usize> {
        if hash.is_empty() {
            return None;
        }
        let same = self.by_hash.get(hash)?.iter().copied();
        let mut same = same.filter(|at| self.docs[*at].1.reader == READER);
        let kind = FileKind::of(Path::new(path));
        same.find(|at| FileKind::of(Path::new(&self.docs[*at].1.name)) == kind)
    }

    /// Whether somebody has read pictures of the document `before`, and none of
    /// `known`, which would take its place.
    fn lacks_what(&self, known: Option<usize>, before: Option<usize>) -> bool {
        let is_read = |at: usize| self.docs[at].1.was_looked_at();
        known != before && before.is_some_and(is_read) && !known.is_some_and(is_read)
    }

    /// The document that a newly read one, of the content `hash` and at `path`,
    /// takes the place of: what `before` it was there, or the same content at
    /// another path, read by an older reader.
    fn forerunner(&self, before: Option<usize>, hash: &str, path: &str) -> Option<usize> {
        let kind = FileKind::of(Path::new(path));
        let same = self.by_hash.get(hash).into_iter().flatten().copied();
        // As in `with_content`: under a name of another kind it is another one.
        let same = same.filter(|at| FileKind::of(Path::new(&self.docs[*at].1.name)) == kind);
        let same: Vec<usize> = same.collect();
        // Its own content is best, then one with pages somebody has read.
        let own = before.filter(|at| same.contains(at));
        let read = same.iter().find(|at| self.docs[**at].1.was_looked_at());
        own.or(read.copied()).or(before).or(same.last().copied())
    }

    /// The document at `at`, to be changed.
    pub(super) fn change(&mut self, at: usize) -> &mut Doc {
        self.changed.insert(at);
        &mut self.docs[at].1
    }

    /// Take all files from the document at `at`, for another one with the same
    /// content. It isn't found by that any more.
    fn clear(&mut self, at: usize) -> Vec<Copy> {
        let doc = &mut self.docs[at].1;
        if let Some(same) = self.by_hash.get_mut(&doc.hash) {
            same.retain(|own| *own != at);
        }
        self.changed.insert(at);
        std::mem::take(&mut doc.files)
    }

    fn put(&mut self, at: usize, file: Copy) {
        self.by_path.insert(file.path.clone(), at);
        self.docs[at].1.files.push(file);
        self.changed.insert(at);
    }

    /// Take the file at `path` from its document.
    fn take(&mut self, path: &str) {
        if let Some(at) = self.by_path.remove(path) {
            self.docs[at].1.files.retain(|file| file.path != path);
            self.changed.insert(at);
        }
    }

    /// Put documents whose name went with a file under that of another one:
    /// their passages are found by it. They are made anew from what is stored,
    /// and get their vectors with the next [`Library::embed`].
    fn rename(&mut self, db: &Axil) -> Result<()> {
        for at in 0..self.docs.len() {
            let (id, doc) = &mut self.docs[at];
            if doc.files.is_empty() || doc.has_its_name() {
                continue;
            }
            let first = doc.files.iter().map(|file| &file.path).min();
            let name = first.map_or("", |path| name_of(path)).to_owned();
            let mut new = Doc {
                name,
                passages: Vec::new(),
                ..doc.clone()
            };
            doc.files.clear();
            let old = std::mem::take(id);
            let mut words = Vec::new();
            for passage in &doc.passages {
                let Some(record) = db.get(passage)? else {
                    continue;
                };
                let mut stored: Stored = serde_json::from_value(record.data)?;
                stored.doc = id.clone();
                let (record, text) = stored.record(&new.name)?;
                new.passages.push(record.id.clone());
                words.push((record.id.clone(), text));
                self.new.push(record);
            }
            let words = words.iter().map(|(id, text)| (id, &text[..]));
            db.index_text_batch(FIELD, &words.collect::<Vec<_>>())?;
            let new_id = std::mem::replace(id, old);
            self.insert(new_id, new);
            self.changed.insert(at);
        }
        Ok(())
    }

    /// Store the changes. Documents without a file are deleted, after they
    /// were stored as such: stopped in between, the next run finds them.
    pub(super) fn store(mut self, db: &Axil) -> Result<()> {
        self.rename(db)?;
        let mut records = self.new;
        for at in self.changed {
            let (id, doc) = &self.docs[at];
            let mut record = Record::new(DOCS, serde_json::to_value(doc)?);
            record.id = id.clone();
            records.push(record);
        }
        if records.is_empty() {
            return Ok(());
        }
        db.replace_internal_batch(&records)?;
        delete_without_file(db, self.docs)
    }
}

fn delete_without_file(db: &Axil, docs: Vec<(RecordId, Doc)>) -> Result<()> {
    let without = docs.into_iter().filter(|(_, doc)| doc.files.is_empty());
    let ids: Vec<RecordId> = without
        .flat_map(|(id, doc)| doc.passages.into_iter().chain([id]))
        .collect();
    db.delete_internal_batch(&ids)?;
    Ok(())
}

/// Finish what a run that was stopped had begun.
fn tidy_up(db: &Axil) -> Result<()> {
    let docs = rows::<Doc>(db, DOCS)?;
    let living = docs.iter().filter(|(_, doc)| !doc.files.is_empty());
    let passages = living.flat_map(|(_, doc)| &doc.passages);
    let embedded = passages.filter(|id| db.has_embedding(id)).count();
    delete_without_file(db, docs)?;
    if db.vector_count().unwrap_or(0) > embedded {
        db.clean_orphaned_vectors();
    }
    Ok(())
}

pub(super) fn rows<T: DeserializeOwned>(db: &Axil, table: &str) -> Result<Vec<(RecordId, T)>> {
    let rows = db.list(table)?.into_iter();
    rows.map(|record| Ok((record.id, serde_json::from_value(record.data)?)))
        .collect()
}

/// The passages of `doc`, with their ids.
pub(super) fn parts_of(db: &Axil, doc: &Doc) -> Result<Vec<(RecordId, Stored)>> {
    let mut parts = Vec::new();
    for id in &doc.passages {
        if let Some(record) = db.get(id)? {
            parts.push((id.clone(), serde_json::from_value(record.data)?));
        }
    }
    Ok(parts)
}

fn add_vectors(db: &Axil, vectors: &[(RecordId, Vec<f32>)]) -> Result<()> {
    let items = vectors.iter().map(|(id, vector)| (id.clone(), &vector[..]));
    match vectors.is_empty() {
        true => Ok(()),
        false => db.add_vectors(&items.collect::<Vec<_>>()),
    }
}

/// Up to `most` passages without a vector, those of short documents first, so
/// that many are soon complete; each as the text to embed. And how many there
/// are in all.
fn waiting(
    db: &Axil,
    most: usize,
    except: &HashSet<RecordId>,
) -> Result<(Vec<(RecordId, String)>, usize)> {
    let mut docs = rows::<Doc>(db, DOCS)?;
    docs.sort_by_key(|(_, doc)| doc.passages.len());
    let (mut texts, mut all) = (Vec::new(), 0);
    for (_, doc) in docs.iter().filter(|(_, doc)| !doc.files.is_empty()) {
        for id in &doc.passages {
            if db.has_embedding(id) || except.contains(id) {
                continue;
            }
            all += 1;
            if texts.len() < most {
                if let Some(record) = db.get(id)? {
                    let stored: Stored = serde_json::from_value(record.data)?;
                    texts.push((id.clone(), with_context(&doc.name, &stored.passage)));
                }
            }
        }
    }
    Ok((texts, all))
}

/// What the source of a passage says about how it was read. Whoever names it
/// says with it that a picture can be misread.
pub(super) fn mark_of(is_sure: Option<bool>) -> &'static str {
    match is_sure {
        Some(true) => " (picture read by AI)",
        Some(false) => " (picture read by AI, unsure)",
        None => "",
    }
}

/// A word that only the passages of `doc` have, to look for others in it alone.
pub(super) fn mark(doc: &RecordId) -> String {
    doc.as_str().to_lowercase()
}

/// The text of a passage with what tells where it is from: a question often
/// names the file or the section, which the passage itself doesn't.
pub(super) fn with_context(name: &str, passage: &Passage) -> String {
    let mut text = String::new();
    // With hardly a word of its own, a page would be all name, and close to
    // every question that has the name in it.
    let letters = passage.text.chars().filter(|c| c.is_alphanumeric());
    if letters.take(20).count() == 20 {
        let stem = Path::new(name).file_stem().unwrap_or_default();
        text = stem.to_string_lossy().replace(['_', '-'], " ");
        text.push('\n');
        let sheet = match &passage.place {
            Some(Place::Sheet(name)) => Some(name),
            _ => None,
        };
        let above: Vec<&str> = passage
            .under
            .iter()
            .chain(sheet)
            .map(String::as_str)
            .collect();
        if !above.is_empty() {
            text.push_str(&above.join(" > "));
            text.push('\n');
        }
    }
    text.push_str(&passage.text);
    text
}

impl Found {
    fn of(meta: &std::fs::Metadata) -> Self {
        let since = |t: std::time::SystemTime| match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => after.as_nanos() as i64,
            Err(before) => -(before.duration().as_nanos() as i64),
        };
        Self {
            bytes: meta.len(),
            modified: meta.modified().map_or(0, since),
        }
    }
}

/// All files of the sources that can be read, by their path.
fn look_through(sources: &[String], report: &mut Report) -> BTreeMap<String, Found> {
    let mut found = BTreeMap::new();
    let mut open: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
    let warn = |report: &mut Report, path: &Path, why: String| {
        report.warnings.push(Failure {
            path: path.display().to_string(),
            why,
        })
    };
    while let Some(path) = open.pop() {
        let is_source = sources.iter().any(|s| Path::new(s) == path);
        if is_link(&path) {
            // What was added was none: one in its place is another thing.
            warn(report, &path, "a link, which was not followed".into());
            continue;
        }
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            // Gone since its folder was listed.
            Err(_) if !is_source => continue,
            Err(e) => {
                warn(report, &path, format!("it was added, but: {e}"));
                continue;
            }
        };
        if meta.is_file() {
            if FileKind::of(&path).is_none() {
                *report.other_kinds.entry(ending(&path)).or_default() += 1;
            } else if let Some(name) = path.to_str() {
                found.insert(name.to_owned(), Found::of(&meta));
            } else {
                warn(report, &path, "it has no Unicode name".into());
            }
            continue;
        }
        let entries = match std::fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(e) => {
                warn(report, &path, e.to_string());
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // `~$` is what Office leaves beside a file it has open.
            let is_ours = !name.starts_with('.')
                && !name.starts_with("~$")
                && !NOT_LOOKED_INTO.contains(&&*name);
            if !is_ours {
                continue;
            }
            // A link can lead to what nobody added, or back up.
            match entry.file_type().is_ok_and(|kind| !kind.is_symlink()) {
                true => open.push(entry.path()),
                false => warn(
                    report,
                    &entry.path(),
                    "a link, which was not followed".into(),
                ),
            }
        }
    }
    found
}

/// Whether the file at `path` belongs to no source, or is certainly no longer
/// there: a drive that isn't connected takes no document with it.
fn is_gone(path: &str, sources: &[String]) -> bool {
    let Some(source) = sources.iter().find(|source| covers(source, path)) else {
        return true;
    };
    let folder = match source == path {
        true => Path::new(source).parent(),
        false => Some(Path::new(source)),
    };
    // Below the source no link is followed: what became one is gone as well. So
    // is a file that became a folder, and what was in a folder that became a
    // file.
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let own = std::fs::metadata(source);
    if is_link(Path::new(source)) || (source != path && own.is_ok_and(|own| !own.is_dir())) {
        return true;
    }
    let within = Path::new(path).ancestors();
    let mut within = within.take_while(|part| *part != Path::new(source));
    let is_gone = |part: &Path| match std::fs::symlink_metadata(part) {
        Ok(meta) if part == Path::new(path) => !meta.is_file(),
        Ok(meta) => !meta.is_dir(),
        Err(e) => matches!(e.kind(), NotFound | NotADirectory),
    };
    let is_gone = match source == path {
        true => is_gone(Path::new(path)),
        false => within.any(is_gone),
    };
    is_gone && folder.is_some_and(Path::is_dir)
}

/// Whether what is at `path` leads elsewhere. A drive that Windows shows as a
/// folder looks like a link, but leads to itself.
fn is_link(path: &Path) -> bool {
    let is_one = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
    is_one && {
        let full = std::fs::canonicalize(path).ok();
        let full = full.as_deref().and_then(without_prefix);
        full.as_deref() != path.to_str()
    }
}

/// Whether `path` is `source` or in it.
fn covers(source: &str, path: &str) -> bool {
    !source.is_empty() && Path::new(path).starts_with(source)
}

/// A path, or a part of one, as it is compared: in small letters, and with the
/// `/` that Windows takes as well.
pub(super) fn plain(path: &str) -> String {
    path.to_lowercase().replace('\\', "/")
}

pub(super) fn name_of(path: &str) -> &str {
    let name = Path::new(path).file_name().and_then(|name| name.to_str());
    name.unwrap_or(path)
}

fn ending(path: &Path) -> String {
    match path.extension() {
        Some(ending) => format!(".{}", ending.to_string_lossy().to_lowercase()),
        None => "without an ending".into(),
    }
}

/// The full path of what is at `path`, or was there: a link in the part that
/// is still there is followed, as when it was added.
fn full_path(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    let mut gone = Vec::new();
    for there in path.ancestors() {
        if let Ok(full) = std::fs::canonicalize(there) {
            return Some(gone.iter().rev().fold(full, |full, name| full.join(name)));
        }
        match there.file_name() {
            Some(name) => gone.push(name),
            None => break,
        }
    }
    Some(path.clone())
}

/// A full path as people write it: Windows puts `\\?\` before it.
fn without_prefix(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{share}"));
    }
    Some(path.strip_prefix(r"\\?\").unwrap_or(path).to_owned())
}

fn hash_of(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}
