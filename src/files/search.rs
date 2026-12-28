//! Finding the passages that answer a question.
//!
//! By their meaning first; the words they share with the question decide
//! between those that are about as close. Names, numbers and years are what a
//! vector blurs, and what people ask for.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::library::{
    mark, mark_of, name_of, rows, with_context, Doc, Library, Stored, DOCS, FIELD,
};
use super::{words, Passage, Place};
use crate::plugin::TextEmbedder;
use crate::{Axil, AxilError, Record, RecordId, Result};

/// How much the words count beside the meaning, which goes from 0 to 1: this
/// much for a passage that has all words of the question, each of them rare.
///
/// Measured against that, and not against the best passage there is, long
/// questions of common words don't outweigh the meaning. The right page was
/// among the first five
/// - for 66.7% of 171 questions about 135 PDFs of many kinds (the tuning half
///   of MMLongBench-Doc), and for 62.6% by the meaning alone;
/// - for 63.3% of 79 questions about 84 annual reports (the tuning half of
///   FinanceBench), and for 64.6% by the meaning alone. Against the best
///   passage it was 51.9% there.
const WORDS: f32 = 0.8;

/// Passages looked at more closely, by meaning and by words each.
const CANDIDATES: usize = 200;

/// Passages without a vector yet that get one while the question waits.
const EMBED_NOW: usize = 8;

/// Passages that follow each other are one answer, up to this many.
const JOINED: usize = 3;

/// The most bytes of a question whose words are looked for: the index takes
/// questions of 512, with the mark of a document.
const QUESTION: usize = 460;

/// Up to this many documents are searched one by one.
const ONE_BY_ONE: usize = 50;

/// What to look for.
#[derive(Debug, Clone)]
pub struct Question<'a> {
    pub text: &'a str,
    /// The most hits.
    pub limit: usize,
    /// Only in files with this in their path, in whatever case.
    pub file: Option<&'a str>,
    /// The most bytes of text in all hits. One hit is always given.
    pub bytes: Option<usize>,
}

/// What was found for a [`Question`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct Answers {
    /// The best first.
    pub hits: Vec<Hit>,
    /// Documents that were searched.
    pub documents: usize,
    /// Passages that can't be found by their meaning yet: `axil files sync`
    /// didn't get to them.
    #[serde(skip_serializing_if = "is_zero")]
    pub not_embedded: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A passage, or some that follow each other, with all it takes to quote it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    /// How to name it as a source: `report.pdf, page 12`.
    pub source: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    /// The first and the last line of a text file, or row of a sheet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<(u32, u32)>,
    /// The headings it stands under.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub under: Vec<String>,
    /// How close it is to the question, by meaning and words: hardly ever
    /// above 1.
    #[serde(serialize_with = "rounded")]
    pub score: f32,
    /// The part that shares most words with the question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    pub text: String,
}

fn rounded<S: serde::Serializer>(score: &f32, to: S) -> std::result::Result<S::Ok, S::Error> {
    to.serialize_f64((f64::from(*score) * 1000.0).round() / 1000.0)
}

/// A passage that may answer the question.
#[derive(Default, Clone, Copy)]
struct Candidate {
    /// `None` without a vector.
    meaning: Option<f32>,
    words: f32,
}

/// A hit being put together: passages `first..=last` of a document.
struct Run {
    doc: RecordId,
    is_sure: Option<bool>,
    first: usize,
    last: usize,
    score: f32,
    parts: Vec<Passage>,
}

impl Library {
    /// Find the passages that answer `question`. Without an `embedder`, by
    /// their words alone.
    pub fn search(
        &self,
        question: &Question,
        embedder: Option<&dyn TextEmbedder>,
    ) -> Result<Answers> {
        // Before the database is open: the first call loads the model.
        let vector = embedder.map(|e| e.embed_query(question.text)).transpose()?;
        let db = self.open()?;
        let docs: HashMap<RecordId, Doc> = rows::<Doc>(&db, DOCS)?
            .into_iter()
            .filter(|(_, doc)| !doc.files.is_empty())
            .collect();
        let wanted = question.file.map(str::to_lowercase);
        let is_wanted = |doc: &Doc| {
            let mut paths = doc.files.iter().map(|file| file.path.to_lowercase());
            wanted
                .as_ref()
                .is_none_or(|part| paths.any(|path| path.contains(part)))
        };
        let within = docs.iter().filter(|(_, doc)| is_wanted(doc));
        let within: Vec<(&RecordId, &Doc)> = within.collect();
        if within.is_empty() && !docs.is_empty() {
            return Err(AxilError::InvalidQuery(format!(
                "no document has \"{}\" in its path",
                question.file.unwrap_or_default()
            )));
        }
        let only = wanted.is_some().then_some(&within[..]);
        let words = question_words(question.text);
        let mut found = candidates(&db, &words, vector.as_deref(), only)?;
        if let (Some(embedder), Some(vector)) = (embedder, &vector) {
            embed_now(&db, &docs, &mut found, embedder, vector)?;
        }
        let passages: usize = docs.values().map(|doc| doc.passages.len()).sum();
        // What BM25 gives for a word that stands often in one passage alone.
        let most = 2.2 * ((1 + passages) as f32).ln() * words.len().max(1) as f32;
        // Without a vector only the words speak for a passage: it goes behind
        // those that are known to be close.
        let mut ranked: Vec<(RecordId, f32)> = found
            .into_iter()
            .map(|(id, c)| (id, c.meaning.unwrap_or(0.0) + WORDS * c.words / most))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let missing = |id: &&RecordId| !db.has_embedding(id);
        let passages = within.iter().flat_map(|(_, doc)| &doc.passages);
        Ok(Answers {
            hits: runs(&db, &docs, ranked, question)?
                .into_iter()
                .filter_map(|run| hit(docs.get(&run.doc)?, run, &wanted, &words))
                .collect(),
            documents: within.len(),
            not_embedded: passages.filter(missing).count(),
        })
    }
}

/// The passages closest to the question, and those with its words: of all
/// documents, or of those in `within`.
fn candidates(
    db: &Axil,
    question: &[String],
    vector: Option<&[f32]>,
    within: Option<&[(&RecordId, &Doc)]>,
) -> Result<HashMap<RecordId, Candidate>> {
    let mut found: HashMap<RecordId, Candidate> = HashMap::new();
    match (vector, within) {
        (Some(vector), None) => {
            for (record, meaning) in db.similar_to_vector(vector, CANDIDATES)? {
                found.entry(record.id).or_default().meaning = Some(meaning);
            }
        }
        // The closest of all may not have one from these files among them.
        (Some(vector), Some(within)) => {
            for id in within.iter().flat_map(|(_, doc)| &doc.passages) {
                if let Some(own) = db.get_vector(id)? {
                    let meaning = Some(closeness(vector, &own));
                    found.entry(id.clone()).or_default().meaning = meaning;
                }
            }
        }
        (None, _) => {}
    }
    for (record, words) in with_words(db, question, within)? {
        let candidate = found.entry(record.id.clone()).or_default();
        candidate.words = words;
        if let (Some(vector), None) = (vector, candidate.meaning) {
            let own = db.get_vector(&record.id)?;
            candidate.meaning = own.map(|own| closeness(vector, &own));
        }
    }
    Ok(found)
}

/// The passages with words of the question, and how much better those fit
/// (BM25) than in the first passage that is left out: a list has an end, and
/// what is just behind it must not count for much less.
fn with_words(
    db: &Axil,
    question: &[String],
    within: Option<&[(&RecordId, &Doc)]>,
) -> Result<Vec<(Record, f32)>> {
    let mut words = String::new();
    for word in question {
        if words.len() + word.len() < QUESTION {
            words.push(' ');
            words.push_str(word);
        }
    }
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let mut end: f32 = 0.0;
    let mut look = |query: &str, limit: usize| -> Result<Vec<(Record, f32)>> {
        let mut found = db.search_field(query, FIELD, limit)?;
        // The index gives `s / (s + 1)`, which makes all good scores look alike.
        for (_, score) in &mut found {
            *score /= (1.0 - *score).max(f32::EPSILON);
        }
        if let Some((_, last)) = found.last().filter(|_| found.len() >= limit) {
            end = end.max(*last);
        }
        Ok(found)
    };
    let mut found = Vec::new();
    match within {
        Some(within) if within.len() <= ONE_BY_ONE => {
            for (doc, _) in within {
                // The mark says where, and nothing about how well.
                let query = format!("+{}^0 +({words})", mark(doc));
                found.extend(look(&query, CANDIDATES)?);
            }
        }
        Some(within) => {
            let within: HashSet<&str> = within.iter().map(|(id, _)| id.as_str()).collect();
            found = look(&words, CANDIDATES * 25)?;
            found.retain(|(record, _)| {
                let doc = record.data.get("doc").and_then(|doc| doc.as_str());
                doc.is_some_and(|doc| within.contains(doc))
            });
        }
        None => found = look(&words, CANDIDATES)?,
    }
    for (_, score) in &mut found {
        *score = (*score - end).max(0.0);
    }
    Ok(found)
}

/// Give the passages that match by words, but have no vector yet, one now, so
/// that a document can be asked about right after it was read.
fn embed_now(
    db: &Axil,
    docs: &HashMap<RecordId, Doc>,
    found: &mut HashMap<RecordId, Candidate>,
    embedder: &dyn TextEmbedder,
    question: &[f32],
) -> Result<()> {
    let mut without: Vec<(RecordId, f32)> = found
        .iter()
        .filter(|(_, c)| c.meaning.is_none())
        .map(|(id, c)| (id.clone(), c.words))
        .collect();
    without.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut new = Vec::new();
    for (id, _) in without.into_iter().take(EMBED_NOW) {
        let Some(stored) = db.get(&id)?.map(read).transpose()? else {
            continue;
        };
        let Some(doc) = docs.get(&stored.doc) else {
            continue;
        };
        // One the model refuses is still found by its words.
        if let Ok(vector) = embedder.embed(&with_context(&doc.name, &stored.passage)) {
            if let Some(candidate) = found.get_mut(&id) {
                candidate.meaning = Some(closeness(question, &vector));
            }
            new.push((id, vector));
        }
    }
    let items: Vec<(RecordId, &[f32])> = new.iter().map(|(id, v)| (id.clone(), &v[..])).collect();
    match items.is_empty() {
        true => Ok(()),
        false => db.add_vectors(&items),
    }
}

/// The best passages of `docs`, those that follow each other joined.
fn runs(
    db: &Axil,
    docs: &HashMap<RecordId, Doc>,
    ranked: Vec<(RecordId, f32)>,
    question: &Question,
) -> Result<Vec<Run>> {
    let mut runs: Vec<Run> = Vec::new();
    let mut bytes = 0;
    for (id, score) in ranked {
        let Some(stored) = db.get(&id)?.map(read).transpose()? else {
            continue;
        };
        let Stored {
            doc,
            n,
            is_sure,
            passage,
        } = stored;
        // A run that was stopped can have left some of a file that is gone.
        if !docs.contains_key(&doc) {
            continue;
        }
        let size = passage.text.len();
        let has_room = question.bytes.is_none_or(|most| bytes + size <= most);
        let neighbour = runs.iter_mut().find(|run| {
            let is_next = n + 1 == run.first || n == run.last + 1;
            run.doc == doc
                && run.is_sure == is_sure
                && is_next
                && run.parts.len() < JOINED
                && run.parts[0].place == passage.place
        });
        if let Some(run) = neighbour {
            if has_room {
                bytes += size;
                match n < run.first {
                    true => run.parts.insert(0, passage),
                    false => run.parts.push(passage),
                }
                (run.first, run.last) = (run.first.min(n), run.last.max(n));
            }
            continue;
        }
        if runs.len() >= question.limit || (!has_room && !runs.is_empty()) {
            break;
        }
        bytes += size;
        runs.push(Run {
            doc,
            is_sure,
            first: n,
            last: n,
            score,
            parts: vec![passage],
        });
    }
    Ok(runs)
}

fn hit(doc: &Doc, run: Run, wanted: &Option<String>, words: &[String]) -> Option<Hit> {
    let mut parts = run.parts.into_iter();
    let first = parts.next()?;
    let (mut lines, mut text) = (first.lines, first.text);
    for part in parts {
        // A table's header is there already.
        let again = part.text.lines().zip(text.lines());
        let again = again.take_while(|(a, b)| a == b).count();
        let rest: Vec<&str> = part.text.lines().skip(again).collect();
        text.push('\n');
        text.push_str(&rest.join("\n"));
        lines = lines.zip(part.lines).map(|(a, b)| (a.0, b.1));
    }
    let is_wanted = |path: &str| {
        let part = wanted.as_ref();
        part.is_none_or(|part| path.to_lowercase().contains(part))
    };
    let path = &doc.files.iter().find(|file| is_wanted(&file.path))?.path;
    let mut source = name_of(path).to_owned();
    match &first.place {
        Some(Place::Page(n)) => source += &format!(", page {n}"),
        Some(Place::Slide(n)) => source += &format!(", slide {n}"),
        Some(Place::Sheet(name)) => source += &format!(", sheet {name}"),
        Some(Place::Line(_)) | None => {}
    }
    source += mark_of(run.is_sure);
    if let Some((from, to)) = lines {
        let what = match first.place {
            Some(Place::Sheet(_)) => "row",
            _ => "line",
        };
        source += &match from == to {
            true => format!(", {what} {from}"),
            false => format!(", {what}s {from}-{to}"),
        };
    } else if let Some(heading) = first.under.last() {
        source += &format!(", \"{heading}\"");
    }
    Some(Hit {
        source,
        path: path.clone(),
        place: first.place,
        lines,
        under: first.under,
        score: run.score,
        quote: quote(&text, words),
        text,
    })
}

/// The sentence or line that shares most with the question.
fn quote(text: &str, words: &[String]) -> Option<String> {
    let mut best = (0, "");
    for part in text.split_inclusive(['\n', '。', '！', '？']) {
        // A `.` ends a sentence before a blank only: not in `3.5`.
        let mut from = 0;
        let ends = part.match_indices(['.', '!', '?']).map(|(at, _)| at + 1);
        let ends = ends.filter(|end| part[*end..].starts_with(' '));
        for end in ends.chain([part.len()]).collect::<Vec<_>>() {
            let sentence = part[from..end].trim();
            from = end;
            let own = words::of(sentence);
            let own: HashSet<&str> = own.split(' ').collect();
            // Long words say more: a sentence with `pumps` is a better answer
            // than one with `the`.
            let shared = words.iter().filter(|word| own.contains(word.as_str()));
            let shared: usize = shared.map(|word| word.chars().count().pow(2)).sum();
            if shared > best.0 {
                best = (shared, sentence);
            }
        }
    }
    (best.0 > 0).then(|| best.1.to_owned())
}

/// The different words of a question.
fn question_words(question: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let words = words::of(question);
    let words = words
        .split(' ')
        .filter(|w| !w.is_empty() && seen.insert(*w));
    words.map(str::to_owned).collect()
}

fn read(record: Record) -> Result<Stored> {
    Ok(serde_json::from_value(record.data)?)
}

/// The cosine of the angle between two vectors.
fn closeness(a: &[f32], b: &[f32]) -> f32 {
    let product = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    let lengths = (product(a, a) * product(b, b)).sqrt();
    product(a, b) / lengths.max(f32::MIN_POSITIVE)
}
