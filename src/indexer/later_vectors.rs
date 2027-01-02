//! Vectors that are made once the rest of an index is stored.
//!
//! The model takes nearly all of the time of a first index, and only one process
//! can have the database open. So a run that is told to
//! ([`ProjectIndexer::with_vectors_later`](super::ProjectIndexer::with_vectors_later))
//! stores everything else, by which code is found by its words, and notes which
//! rows still need a vector. Then, a portion at a time, [`WaitingTexts::read`]
//! takes their texts, [`WaitingTexts::embed`] runs the model while the database
//! may be closed, and [`NewVectors::store`] keeps the vectors. Whoever is cut off
//! loses one portion, and anyone can go on.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::db::TABLE_VECTORS_WAITING;
use crate::plugin::TextEmbedder;
use crate::{Axil, AxilError, Record, RecordId};

/// So many ids a note has. The model sorts the texts of a note by their length.
const IDS_PER_NOTE: usize = 128;

/// Whether the vectors of this database can be made later, with a model that can
/// be told from another then.
pub(super) fn can_wait(db: &Axil) -> bool {
    db.has_vector_index() && model_of(db).is_some()
}

fn model_of(db: &Axil) -> Option<String> {
    db.embedder()?.model_identity()
}

/// Note that these rows need a vector for the text they now have.
pub(super) fn wait_for_vectors(db: &Axil, ids: &[RecordId]) -> crate::Result<()> {
    let notes: Vec<Record> = ids
        .chunks(IDS_PER_NOTE)
        .map(|ids| {
            let ids: Vec<&str> = ids.iter().map(RecordId::as_str).collect();
            Record::new(TABLE_VECTORS_WAITING, json!({ "ids": ids }))
        })
        .collect();
    db.storage().replace_many(&notes, false)?;
    Ok(())
}

/// Whether any row of the index still waits for its vector.
pub(super) fn are_waiting(db: &Axil) -> bool {
    db.storage()
        .count(TABLE_VECTORS_WAITING)
        .is_ok_and(|notes| notes > 0)
}

/// How many rows of the index still wait for their vector.
pub fn vectors_waiting(db: &Axil) -> crate::Result<usize> {
    let notes = db.storage().list(TABLE_VECTORS_WAITING, usize::MAX, 0)?;
    Ok(notes.iter().map(|note| noted_ids(note).count()).sum())
}

fn noted_ids(note: &Record) -> impl Iterator<Item = RecordId> + '_ {
    let ids = note.data.get("ids").and_then(Value::as_array);
    let ids = ids.into_iter().flatten().filter_map(Value::as_str);
    ids.filter_map(|id| RecordId::from_string(id).ok())
}

/// A note, and what it holds of each row it names.
struct Noted<T> {
    note: RecordId,
    rows: Vec<T>,
}

/// Texts of rows that wait for their vector, to be embedded while the database
/// is closed.
pub struct WaitingTexts {
    notes: Vec<Noted<(RecordId, String)>>,
}

impl WaitingTexts {
    /// The texts of those that have waited longest: about `count` of them.
    pub fn read(db: &Axil, count: usize) -> crate::Result<Self> {
        let count = count.div_ceil(IDS_PER_NOTE);
        let mut notes = Vec::new();
        for note in db.storage().list(TABLE_VECTORS_WAITING, count, 0)? {
            let mut rows = Vec::new();
            for id in noted_ids(&note) {
                // A later run may have removed the row.
                let row = db.storage().get(&id)?;
                if let Some(text) = row.as_ref().and_then(Axil::embedding_text) {
                    rows.push((id, text));
                }
            }
            notes.push(Noted {
                note: note.id,
                rows,
            });
        }
        Ok(Self { notes })
    }

    /// Whether nothing waits any more.
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    /// Embed the texts, until `time` has passed: those that are left then go on
    /// waiting. `progress` gets the number of texts just done, now and then.
    ///
    /// A text that the model can't take stays without a vector. If it can't take
    /// any, that is an error, and all go on waiting.
    pub fn embed(
        self,
        embedder: &dyn TextEmbedder,
        time: Duration,
        progress: &mut dyn FnMut(usize),
    ) -> crate::Result<NewVectors> {
        let start = Instant::now();
        let mut new = NewVectors {
            notes: Vec::new(),
            model: embedder.model_identity(),
            failed: 0,
        };
        for Noted { note, rows } in self.notes {
            if !new.notes.is_empty() && start.elapsed() >= time {
                break;
            }
            let count = rows.len();
            let (vectors, error) = embed_each(embedder, &rows);
            let rows: Vec<(RecordId, String, Vec<f32>)> = rows
                .into_iter()
                .zip(vectors)
                .filter_map(|((id, text), vector)| Some((id, text, vector?)))
                .collect();
            if let Some(error) = error.filter(|_| rows.is_empty()) {
                // Not these texts but the model. What was done before is kept.
                if new.notes.is_empty() {
                    return Err(error);
                }
                break;
            }
            new.failed += count - rows.len();
            new.notes.push(Noted { note, rows });
            progress(count);
        }
        Ok(new)
    }
}

/// The vector of each text, or `None` for one that can't be embedded, and the
/// first error.
fn embed_each(
    embedder: &dyn TextEmbedder,
    rows: &[(RecordId, String)],
) -> (Vec<Option<Vec<f32>>>, Option<AxilError>) {
    if rows.is_empty() {
        return (Vec::new(), None);
    }
    let texts: Vec<&str> = rows.iter().map(|(_, text)| text.as_str()).collect();
    // The store takes no other, and refuses all that come with one.
    let usable = |vector: Vec<f32>| {
        let is_usable = vector.iter().all(|n| n.is_finite()) && vector.iter().any(|n| *n != 0.0);
        is_usable.then_some(vector)
    };
    match embedder.embed_batch(&texts) {
        Ok(vectors) if vectors.len() == texts.len() => {
            return (vectors.into_iter().map(usable).collect(), None);
        }
        _ => {}
    }
    let mut first_error = None;
    let vectors = texts.iter().map(|text| match embedder.embed(text) {
        Ok(vector) => usable(vector),
        Err(error) => {
            first_error.get_or_insert(error);
            None
        }
    });
    (vectors.collect(), first_error)
}

/// Vectors that are made but not stored yet.
pub struct NewVectors {
    notes: Vec<Noted<(RecordId, String, Vec<f32>)>>,
    model: Option<String>,
    failed: usize,
}

impl NewVectors {
    /// How many texts could not be embedded. They stay without a vector.
    pub fn failed(&self) -> usize {
        self.failed
    }

    /// Store the vectors, and return how many. One whose row has another text by
    /// now, or is gone, is left out: whoever changed the row saw to it.
    ///
    /// An error if `db` now has another model than the one that made them. They
    /// all go on waiting then.
    pub fn store(&self, db: &Axil) -> crate::Result<usize> {
        if self.model.is_none() || model_of(db) != self.model {
            return Err(AxilError::InvalidQuery(
                "the embedding model of the database was changed while vectors were made".into(),
            ));
        }
        let mut vectors: Vec<(RecordId, &[f32])> = Vec::new();
        for (id, text, vector) in self.notes.iter().flat_map(|note| &note.rows) {
            let row = db.storage().get(id)?;
            let now = row.as_ref().and_then(Axil::embedding_text);
            if now.as_ref() == Some(text) {
                vectors.push((id.clone(), vector));
            }
        }
        if !vectors.is_empty() {
            db.add_vectors(&vectors)?;
        }
        // The vectors first: a run that is cut off here makes them once more.
        let notes: Vec<RecordId> = self.notes.iter().map(|note| note.note.clone()).collect();
        db.delete_internal_batch(&notes)?;
        Ok(vectors.len())
    }
}
