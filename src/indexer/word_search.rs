//! Finds code by the words of a question: a BM25 ranking over what the index
//! keeps of every function, type and file. It needs no embedding model, so it
//! also answers where there is no time to load one, such as at a prompt.
//!
//! The full-text engine can't rank these. To it `SessionCookieStore` is one
//! word, which a question about a "session cookie" doesn't hold, and "saved"
//! isn't "save".

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::other_languages::Question;
use super::recall::{
    dedupe_proxy_pointers, last_name_part, lone_name, record_to_recall_result, RecallResult,
    NAME_SEPARATORS,
};
use super::word_table::{Place, Places, WordTable};
use super::ProxyKind;
use crate::{Axil, IndexConfig, Record, RecordId};

/// Where a word can stand, each with its weight: a word of the name or the path
/// says more than one of the signature or the comment. The index has the first
/// three. The code itself is read for the best hits only.
///
/// These and the weights below were tuned on the texts named at [`WORTH`]: eight
/// times on one half of the projects, and each time the other half gained too.
const FIELD_WEIGHTS: [f32; 4] = [2.0, 1.5, 0.6, 0.4];
const NAME: usize = 0;
const PATH: usize = 1;
const TEXT: usize = 2;
const CODE: usize = 3;
const INDEXED: std::ops::Range<usize> = NAME..CODE;

/// Of so many places the code is read. For the commit messages of Django,
/// FastAPI and Flask, 100 gave hardly more right hints than 40.
const LOOK_INTO: usize = 40;
/// A longer line is data or made by a program, and its words say nothing.
const LONGEST_LINE: usize = 1_000;
/// How many words the code of a function has, more or less.
const USUAL_CODE_WORDS: f32 = 120.0;

/// BM25's usual saturation, and a weaker length normalization than usual:
/// a function with a long comment isn't less relevant for it.
const K1: f32 = 1.2;
const B: f32 = 0.55;

/// What a written name counts in the order, beside a word that only this place has.
/// The names in a report are also those of what was called, not only of what is
/// wrong. In what a hint is worth, it counts in full.
const WRITTEN: f32 = 0.7;
/// What a name with a capital letter counts, mostly a type. A function that does
/// something with it is wanted more often. To tell React's components from types,
/// which are functions with a capital letter, gave no more right hints.
const TYPE_WEIGHT: f32 = 0.8;
/// How much more a function counts for being long, for each time that it is e
/// times as long as [`COMMON_CODE_WORDS`]: there is more in it to be meant. A
/// function of one line mostly only passes something on.
const LENGTH: f32 = 0.13;
const COMMON_CODE_WORDS: f32 = 60.0;
/// The part of the best other score in its file that a function or type gets: a file
/// with several that fit is about the question.
const COMPANY: f32 = 0.15;

/// A test, a page of documentation and a whole file say where to read about
/// something, and so do an example, a settings file and TypeScript's
/// declarations. The question is mostly where it is done.
const TEST_WEIGHT: f32 = 0.5;
const DOCS_WEIGHT: f32 = 0.5;
/// Code of the website or of the tools for the work on the project.
const SIDE_WEIGHT: f32 = 0.75;
const WHOLE_FILE_WEIGHT: f32 = 0.7;
const DECLARATION_WEIGHT: f32 = 0.7;

/// A text of more words than this tells a story, or a log is pasted in it. What
/// it asks for is a part of it: see [`words_to_ask`].
const MAX_WORDS: usize = 32;
/// If a long text has no question, what is wanted mostly comes last: as many of
/// its last sentences as have this many words.
const ENOUGH_WORDS: usize = 4;
/// Of a text with more words, the ones that say most are searched for. For the
/// reports of [`WORTH`], 16 and 40 gave no more right hints.
const BEST_WORDS: usize = 24;
/// What a word counts for more if it is in the title of a text, and again if it
/// is in what the text asks for. One that is there twice has 0.7 more.
const STRESSED: f32 = 2.0;

/// A written name that more places have doesn't say which is meant.
const MOST_OF_ONE_NAME: usize = 3;

/// A hint is shown if its words are worth so much: 1 is a word that no other
/// place has. A place without one of them in its name needs more.
///
/// These numbers and [`LEAD`] are from texts for which it is known which functions
/// were meant: bug reports (480 of Python projects, 273 of TypeScript, JavaScript
/// and Rust ones), commit messages, and the issues of 27 other projects. Just above
/// these limits about half of the hints are right. Of the wrong ones, half are in the
/// right file, and an agent with such a one took a quarter fewer tokens for 16 issues.
/// With limits a sixth lower, twice as many texts about no code would get one.
const WORTH: f32 = 0.68;
const WORTH_WITHOUT_NAME: f32 = 0.98;
/// Of a text of no more words than this, and without a written name, the best place
/// must have at least [this part](PART_IF_SHORT). If it is no question either, it must
/// be worth more, too. "Commit the changes with a good message" has words that some
/// name has, but it is about none. With 24 words, bug reports lost right hints by it.
const SHORT: usize = 16;
const WORTH_IF_SHORT: f32 = 0.85;
const WORTH_IF_SHORT_WITHOUT_NAME: f32 = 1.02;
const PART_IF_SHORT: f32 = 0.2;
/// One of two or three words is soon in some name, and much of what is said in passing
/// is that short: "which files did you change?" Without a written name, a text with fewer
/// words that count must be worth so many times more.
const FEW_WORDS: usize = 4;
const WORTH_IF_FEW_WORDS: f32 = 1.2;
/// A text with so many [known words](Ranked::known) is mostly about the project's
/// code. 82 of 86 bug reports without a hint have them, and of the prompts about
/// something else, such as "commit the changes", 9 in 100.
const ABOUT_THE_CODE: usize = 6;
/// The best place must have so many times the score of the fourth in other
/// files. If places all over the project fit about equally, the words don't say
/// which is meant. Others in its own file only confirm it.
const LEAD: f32 = 1.15;
/// A place with less than this part of the best one's score isn't shown. That
/// left out a quarter of the places, and at most 4 in 100 lists lost their only
/// right one.
const WORTH_A_LOOK: f32 = 0.5;

/// In an index with fewer entries, a word that most of them have can still be
/// what the question is about.
const SMALL_PROJECT: f32 = 20.0;
/// What a project with fewer entries counts as, see [`rarity`].
const FEW_PLACES: f32 = 100.0;
/// In a project with fewer entries than this, a smaller [part](PART_IF_SHORT) is enough,
/// down to this one at [`FEW_PLACES`]: most of what someone says of a bug is in no
/// place there. To count only the code as its size did no better.
const MANY_PLACES: f32 = 800.0;
const PART_IF_FEW: f32 = 0.1;

/// What [`search_by_words`] found.
#[derive(Debug, Clone, Default)]
pub struct WordHits {
    /// Pointers into the code, best first.
    pub hits: Vec<RecallResult>,
    /// How many words the question has, without those that say nothing here.
    pub asked: usize,
    /// How many of them the best hit has.
    pub matched: usize,
    /// How much of the question these words are, from 0 to 1. A rare word
    /// counts for more than one that half the project has.
    pub coverage: f32,
    /// Whether one of them is in the best hit's name.
    pub in_name: bool,
    /// Whether the question has every word of the best hit's own name, and
    /// that name is more than one word.
    pub whole_name: bool,
}

impl WordHits {
    /// Whether the best hit is about the question, and its words didn't just
    /// meet there by chance.
    ///
    /// A few words do that easily, so of a short question nearly all must be
    /// there. A long one tells more than one place can hold, so no part of it
    /// is asked for, but a number of words that chance doesn't bring together.
    pub fn is_clear(&self) -> bool {
        let enough = if self.asked < 4 { 0.75 } else { 0.5 };
        let good_part = self.matched >= 2 && self.coverage >= enough;
        let many = self.matched >= 4 || (self.matched >= 3 && self.whole_name);
        self.in_name && (good_part || many)
    }
}

/// Code for the words of `question`, at most `top_k` pointers. Tests and
/// documentation rank lower unless the question is about them.
///
/// Goes through the words of every place. Of a very large project whose index has
/// no [table of them](prepare) it finds nothing.
pub fn search_by_words(db: &Axil, question: &str, top_k: usize) -> crate::Result<WordHits> {
    let other = Question::of(question);
    if top_k == 0 || question_words(&at_first_sight(question, &other)).is_empty() {
        return Ok(WordHits::default());
    }
    let Some(words) = WordTable::read(db)? else {
        return Ok(WordHits::default());
    };
    let places = words.places(|_| true);
    let question = in_english(question, &other, &places);
    let asked = equally(&without_project(&question, words.project()));
    Ok(rank(&places, asked, &HashMap::new(), top_k, None, &rows_of(db)).by_words)
}

/// Store the words of the places in the index, which makes every search here much
/// quicker. An index run does it too, so this is for the index of an older version.
/// Returns whether there was anything to do.
pub fn prepare(db: &Axil) -> crate::Result<bool> {
    super::word_table::write_if_missing(db)
}

/// Whether [`prepare`] has anything to do.
pub fn is_unprepared(db: &Axil) -> crate::Result<bool> {
    Ok(super::word_table::run_without(db)?.is_some())
}

/// The row of a place by its id.
type RowOf<'a> = &'a dyn Fn(&str) -> Option<Record>;

fn rows_of(db: &Axil) -> impl Fn(&str) -> Option<Record> + '_ {
    |id| db.get(&RecordId::from_string(id).ok()?).ok()?
}

/// A place to show beside a prompt.
#[derive(Debug, Clone)]
pub struct Hint {
    /// Where it is.
    pub hit: RecallResult,
    /// Whether it is a function or type, not a file or a part of a document.
    pub is_code: bool,
    /// The line in which the next function or type of the file begins.
    pub next: Option<usize>,
    /// Whether the file was looked at and is as the index knows it, so that the
    /// lines are right.
    pub unchanged: bool,
}

/// What a look into the code for a user's prompt gave.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct PromptHints {
    /// The places to show beside the prompt, best first.
    pub hints: Vec<Hint>,
    /// Whether the prompt seems to be about the code, but no place stands out.
    /// Another search for the same words finds nothing clearer.
    pub nothing_clear: bool,
}

/// What reads the code of places, in their order. Empty where it can't.
type ReadCode<'a> = &'a mut dyn FnMut(&[&Place]) -> Vec<String>;

/// Code to show beside a user's prompt, or nothing when the prompt doesn't seem
/// to be about a place in the code.
///
/// The prompt can be long, such as a bug report or a pasted log. What counts most
/// are its title, its question or its last sentences, and words that it repeats.
/// A name written in it (`parse_config`, `URLResolver`) counts as much as a word
/// that only one place has, and so does a line (`src/cart.rs:12`).
///
/// This knows only what the index has. [`hints_with_files`] finds more.
pub fn hints_for_prompt(db: &Axil, prompt: &str, top_k: usize) -> crate::Result<Vec<Hint>> {
    Ok(look_for_prompt(db, None, prompt, top_k)?.hints)
}

/// As [`hints_for_prompt`], with a look into the files of the project at
/// `root`: the question's words are also searched for in the code of the best
/// hits. That finds a function whose name and comment say it in other words,
/// and leaves out one that only has a similar name.
pub fn hints_with_files(
    db: &Axil,
    root: &Path,
    config: &IndexConfig,
    prompt: &str,
    top_k: usize,
) -> crate::Result<Vec<Hint>> {
    Ok(look_for_prompt(db, Some((root, config)), prompt, top_k)?.hints)
}

/// The hints of [`hints_with_files`], or of [`hints_for_prompt`] without a
/// `project`, and whether the code was searched in vain.
pub fn look_for_prompt(
    db: &Axil,
    project: Option<(&Path, &IndexConfig)>,
    prompt: &str,
    top_k: usize,
) -> crate::Result<PromptHints> {
    let prompt = &without_form(prompt);
    let lines = lines_in(prompt);
    let has_place = !lines.is_empty() || !names_in(prompt).is_empty();
    let other = Question::of(prompt);
    let no_question = !has_place && question_words(&at_first_sight(prompt, &other)).len() < 2;
    if top_k == 0 || no_question {
        return Ok(PromptHints::default());
    }
    let Some(words) = WordTable::read(db)? else {
        return Ok(PromptHints::default());
    };
    let places = words.places(|path| !is_about_the_work(path));
    let prompt = without_project(&in_english(prompt, &other, &places), words.project());
    let mut starts: Starts = HashMap::new();
    for (i, place) in places.all().iter().enumerate() {
        if place.is_symbol {
            starts.entry(place.path).or_default().push((place.line, i));
        }
    }
    let next_after = |path: &str, line: Option<usize>| {
        let lines = starts.get(path)?.iter().map(|(line, _)| *line);
        lines.filter(|next| Some(*next) > line).min()
    };
    let total = places.all().len() as f32;
    let mut written: HashMap<usize, f32> = HashMap::new();
    for places in named(places.all(), &names_in(&prompt)) {
        for &i in &places {
            *written.entry(i).or_default() += rarity(total, places.len() as f32);
        }
    }
    for i in at_lines(&starts, &lines) {
        *written.entry(i).or_default() += rarity(total, 1.0);
    }
    let mut unchanged = HashSet::new();
    let mut read = |places: &[&Place]| {
        let Some((root, config)) = project else {
            return vec![String::new(); places.len()];
        };
        let code = places.iter().filter(|place| place.is_symbol);
        let paths = code.map(|place| place.path.to_string());
        unchanged = super::freshness::unchanged_among(db, root, config, &paths.collect());
        read_code(root, places, &unchanged, next_after)
    };
    let most = top_k.max(LOOK_INTO + MAX_WORDS);
    let ranked = Ranked {
        is_question: sentences(&prompt).into_iter().any(is_question),
        ..rank(
            &places,
            weighed(&prompt),
            &written,
            most,
            Some(&mut read),
            &rows_of(db),
        )
    };
    let clear = ranked.is_clear();
    let is_about_code = ranked.known >= ABOUT_THE_CODE;
    let mut hits = ranked.by_words.hits;
    // Someone who writes a name in a short prompt means it. A long text has names
    // of everything.
    let is_short = question_words(&prompt).len() <= MAX_WORDS;
    let enough = hits.first().map_or(0.0, |best| best.score * WORTH_A_LOOK);
    let is_meant = |hit: &RecallResult| is_short && hit.why.as_deref() == Some(WHY_NAMED);
    hits.retain(|hit| is_meant(hit) || (clear && hit.score >= enough));
    hits.sort_by_key(|hit| !is_meant(hit));
    let hint = |hit: RecallResult| {
        let path = hit.path.as_deref().unwrap_or("");
        Hint {
            is_code: hit.kind.as_deref() == Some(ProxyKind::Symbol.as_str()),
            next: next_after(path, hit.line_start),
            unchanged: unchanged.contains(path),
            hit,
        }
    };
    let hits = dedupe_proxy_pointers(hits, top_k);
    Ok(PromptHints {
        nothing_clear: hits.is_empty() && is_about_code,
        hints: hits.into_iter().map(hint).collect(),
    })
}

/// `text` with English words in the place of those that `other` has of it: the ones
/// that most files have.
fn in_english<'t>(text: &'t str, other: &Option<Question>, places: &Places) -> Cow<'t, str> {
    let Some(other) = other else {
        return Cow::Borrowed(text);
    };
    let words = other.candidates().into_iter().map(as_in_index);
    let files = places.files_with(words.collect());
    let files_with = |word: &str| files.get(&as_in_index(word)).copied().unwrap_or(0);
    Cow::Owned(other.in_english(files_with))
}

/// The same before anything of the project is read.
fn at_first_sight<'t>(text: &'t str, other: &Option<Question>) -> Cow<'t, str> {
    match other {
        Some(other) => Cow::Owned(other.in_english(|_| 1)),
        None => Cow::Borrowed(text),
    }
}

/// The code of `places`, each up to the next function or type at the latest.
/// Only of files in `unchanged`: elsewhere those lines are of something else by
/// now.
fn read_code(
    root: &Path,
    places: &[&Place],
    unchanged: &HashSet<String>,
    next_after: impl Fn(&str, Option<usize>) -> Option<usize>,
) -> Vec<String> {
    let mut of_file: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, place) in places.iter().enumerate() {
        if place.is_symbol && unchanged.contains(place.path) {
            of_file.entry(place.path).or_default().push(i);
        }
    }
    let mut all = vec![String::new(); places.len()];
    for (path, of_file) in of_file {
        let source = std::fs::read_to_string(root.join(path)).unwrap_or_default();
        let lines: Vec<&str> = source.lines().collect();
        for i in of_file {
            let first = places[i].line;
            let next = next_after(path, Some(first));
            let symbol = places[i].symbol;
            if let Some(extent) = super::excerpt::extent(&lines, first, symbol, next) {
                let code = lines[first - 1..extent.last].iter();
                let code = code.filter(|line| line.len() <= LONGEST_LINE);
                all[i] = code.copied().collect::<Vec<_>>().join("\n");
            }
        }
    }
    all
}

/// Of each file the lines in which its functions and types begin, each with the
/// number of its place.
type Starts<'a> = HashMap<&'a str, Vec<(usize, usize)>>;

/// How much a word says that `having` of `total` places have. In a small project
/// a word can be common only because there is little else, so such a project counts
/// as one of [`FEW_PLACES`].
fn rarity(total: f32, having: f32) -> f32 {
    let total = total.max(FEW_PLACES);
    (1.0 + (total - having + 0.5) / (having + 0.5)).ln()
}

/// A word to search for, and how much it counts beside the others.
struct Asked {
    word: String,
    weight: f32,
}

/// A place with at least one of the question's words: how often each stands
/// in each field, and how long the fields are.
struct Candidate<'a> {
    place: &'a Place<'a>,
    counts: Vec<[u32; 4]>,
    lengths: [u32; 4],
    /// What the names and lines in the text add that mean this place.
    written: f32,
}

impl<'a> Candidate<'a> {
    /// What tells it from the others.
    fn key(&self) -> (&'a str, &'a str, usize) {
        (self.place.path, self.place.symbol, self.place.line)
    }

    /// Whether the question's word `i` is in what the index has of it.
    fn has(&self, i: usize) -> bool {
        self.counts[i][INDEXED].iter().any(|&n| n > 0)
    }

    /// See [`LENGTH`]. 1 while the code isn't read.
    fn weight_of_length(&self) -> f32 {
        match self.lengths[CODE] {
            0 => 1.0,
            words => {
                let times = (words as f32 / COMMON_CODE_WORDS).ln();
                1.0 + LENGTH * times.clamp(-1.5, 2.0)
            }
        }
    }

    fn count_code(&mut self, code: &str, words: &[String]) {
        each_word(code, |word| {
            self.lengths[CODE] += 1;
            if let Some(i) = words.iter().position(|w| w == word) {
                self.counts[i][CODE] += 1;
            }
        });
    }
}

/// The best places for a question, and how sure that is.
#[derive(Debug, Default)]
struct Ranked {
    by_words: WordHits,
    /// What the words of the best hit are worth, as in [`WORTH`].
    worth: f32,
    /// How many times the score of the fourth place in other files it has.
    lead: f32,
    /// Whether its name or a line of it stands in the text.
    is_written: bool,
    /// Whether the text has no more words than [`SHORT`].
    is_short: bool,
    /// Whether the text asks something. `rank` knows only its words.
    is_question: bool,
    /// The part of what the text's words say that it has, its code included.
    part: f32,
    /// How many of the words searched for count and are somewhere in the project.
    known: usize,
    /// How many places the project has.
    total: f32,
}

impl Ranked {
    /// Whether the best hit is about the text, and stands out.
    fn is_clear(&self) -> bool {
        let has_name = self.by_words.in_name || self.is_written;
        let is_vague = self.is_short && !self.is_written;
        let mut enough = match (is_vague && !self.is_question, has_name) {
            (false, true) => WORTH,
            (false, false) => WORTH_WITHOUT_NAME,
            (true, true) => WORTH_IF_SHORT,
            (true, false) => WORTH_IF_SHORT_WITHOUT_NAME,
        };
        if is_vague && self.by_words.asked < FEW_WORDS {
            enough *= WORTH_IF_FEW_WORDS;
        }
        let size = (self.total / FEW_PLACES).ln() / (MANY_PLACES / FEW_PLACES).ln();
        let part = PART_IF_FEW + (PART_IF_SHORT - PART_IF_FEW) * size.clamp(0.0, 1.0);
        let has_part = !is_vague || self.part >= part;
        has_part && self.worth >= enough && self.lead >= LEAD
    }
}

/// The places that have the words of `asked`, best first. `written` says what the
/// names and lines in the text add to places, each by its number in `places`.
fn rank<'a>(
    places: &'a Places<'a>,
    asked: Vec<Asked>,
    written: &HashMap<usize, f32>,
    top_k: usize,
    read: Option<ReadCode>,
    row_of: RowOf,
) -> Ranked {
    let total = places.all().len() as f32;
    // A long text has hundreds of words, and which of them are rare is known only
    // after all places. So first only where each stands: place, word, field.
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    let mut having = vec![0u32; asked.len()];
    let numbers = asked.iter().enumerate();
    let numbers: HashMap<&str, usize> = numbers.map(|(i, a)| (a.word.as_str(), i)).collect();
    let mut last_with = vec![usize::MAX; asked.len()];
    let of_place = places.find(&numbers, |at, i, field| {
        found.push((at, i, field));
        if last_with[i] != at {
            last_with[i] = at;
            having[i] += 1;
        }
    });
    let mut lengths = [0u64; INDEXED.end];
    for own in &of_place {
        for (all, own) in lengths.iter_mut().zip(own) {
            *all += u64::from(*own);
        }
    }
    let rarity_of = |i: usize| rarity(total, having[i] as f32);
    // A word that is nowhere in the project says that the question is about
    // something else, but not if it is of another script than the code: then
    // only the question's language differs. A word that most of the project
    // has, such as its name in every path, fits any place in it.
    let counts = |i: usize| match having[i] {
        0 => asked[i].word.is_ascii(),
        n => n as f32 <= total / 2.0 || total < SMALL_PROJECT,
    };
    let is_short = (0..asked.len()).filter(|&i| counts(i)).count() <= SHORT;
    // Only a prompt is cut. A search must know how many of its words are nowhere.
    let best = match read {
        Some(_) => best_words(&asked, &having, rarity_of),
        None => (0..asked.len()).collect(),
    };
    let known = best.iter().filter(|&&i| having[i] > 0);
    let most = known.map(|&i| asked[i].weight).fold(1.0, f32::max);
    // Only the code can have one of the others. That is no reason to count for more.
    let weight_of = |&i: &usize| (asked[i].weight / most).min(1.0) * rarity_of(i);
    let weights: Vec<f32> = best.iter().map(weight_of).collect();
    let rarity_of_word: Vec<f32> = best.iter().map(|&i| rarity_of(i)).collect();
    let counted: Vec<usize> = (0..best.len()).filter(|&i| counts(best[i])).collect();
    let having: Vec<u32> = best.iter().map(|&i| having[i]).collect();
    let words: Vec<String> = best.iter().map(|&i| asked[i].word.clone()).collect();

    let mut place_of = vec![None; asked.len()];
    for (place, &i) in best.iter().enumerate() {
        place_of[i] = Some(place);
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut found = found.into_iter().peekable();
    for (at, (place, [name, path, text])) in places.all().iter().zip(of_place).enumerate() {
        let written = written.get(&at).copied().unwrap_or(0.0);
        let mut counts = Vec::new();
        while let Some((_, i, field)) = found.next_if(|(of, ..)| *of == at) {
            if let Some(place) = place_of[i] {
                counts.resize(words.len(), [0u32; 4]);
                counts[place][field] += 1;
            }
        }
        if !counts.is_empty() || written > 0.0 {
            counts.resize(words.len(), [0; 4]);
            candidates.push(Candidate {
                place,
                counts,
                lengths: [name, path, text, 0],
                written,
            });
        }
    }

    let [name, path, text] = lengths.map(|n| (n as f32 / total.max(1.0)).max(1.0));
    let average = [name, path, text, USUAL_CODE_WORDS];
    let about = About::of(&words);
    let score = |c: &Candidate| {
        let words = bm25(c, &weights, &average) * c.weight_of_length();
        (WRITTEN * c.written + words) * about.weight_of(c.place)
    };
    // Equal scores by place, so that a new index gives the same answer.
    let in_order = |(a, x): &(f32, Candidate), (b, y): &(f32, Candidate)| {
        b.total_cmp(a).then_with(|| x.key().cmp(&y.key()))
    };
    let best_first = |candidates: Vec<Candidate<'a>>| {
        let scored = candidates.into_iter().map(|c| (score(&c), c));
        let mut scored: Vec<(f32, Candidate)> = scored.collect();
        scored.sort_by(in_order);
        scored
    };
    let mut scored = best_first(candidates);
    let mut others = Vec::new();
    let is_read = read.is_some();
    if let Some(read) = read {
        // One symbol can have two proxies, and two symbols of a file one name.
        let mut seen = HashSet::new();
        scored.retain(|(_, c)| seen.insert(c.key()));
        others = scored.split_off(scored.len().min(LOOK_INTO));
        // Someone who names a place wants to see it, however little else fits.
        let is_written = |(_, c): &(f32, Candidate)| c.written > 0.0;
        let (named, rest): (Vec<_>, Vec<_>) = others.into_iter().partition(is_written);
        others = rest;
        scored.extend(named.into_iter().take(MAX_WORDS));
        let mut first: Vec<Candidate> = scored.into_iter().map(|(_, c)| c).collect();
        let code = read(&first.iter().map(|c| c.place).collect::<Vec<_>>());
        for (candidate, code) in first.iter_mut().zip(&code) {
            candidate.count_code(code, &words);
        }
        scored = best_first(first);
        add_company(&mut scored);
    }

    let Some((best_score, best)) = scored.first() else {
        return Ranked::default();
    };
    let asked = counted;
    let worth_of = |words: &[usize]| words.iter().map(|&i| rarity_of_word[i]).sum::<f32>();
    let has: Vec<usize> = asked.iter().copied().filter(|&i| best.has(i)).collect();
    let coverage = worth_of(&has) / worth_of(&asked).max(f32::MIN_POSITIVE);
    let has_anywhere = |&&i: &&usize| best.counts[i].iter().any(|&n| n > 0);
    let there: f32 = asked.iter().filter(has_anywhere).map(|&i| weights[i]).sum();
    let all: f32 = asked.iter().map(|&i| weights[i]).sum();
    let own = best.place.path;
    let is_elsewhere = |(_, c): &(f32, &Candidate)| c.place.path != own;
    // One large file can have all the places whose code was read. The others have no
    // company in their score, so it is left out of all.
    let alone = |(with_company, c): &(f32, Candidate)| match is_read {
        true => score(c),
        false => *with_company,
    };
    let looked_into = scored.iter().map(|hit| (alone(hit), &hit.1));
    let elsewhere = looked_into.chain(others.iter().map(|(score, c)| (*score, c)));
    let elsewhere = elsewhere.filter(is_elsewhere).map(|(score, _)| score);
    let mut elsewhere: Vec<f32> = elsewhere.collect();
    elsewhere.sort_by(|a, b| b.total_cmp(a));
    let fourth = elsewhere.get(3).copied().unwrap_or(0.0);
    let in_name = asked.iter().any(|&i| best.counts[i][NAME] > 0);
    let own_name = question_words(last_name_part(best.place.symbol));
    let whole_name = own_name.len() > 1 && own_name.iter().all(|word| words.contains(word));
    // A few more than asked for: one symbol can have two proxies.
    let hits = scored
        .iter()
        .take(top_k.saturating_mul(3))
        .filter_map(|(score, c)| {
            let is_written = c.written > 0.0;
            let why = if is_written { WHY_NAMED } else { WHY_WORDS };
            pointer(&row_of(c.place.id)?, *score, why)
        })
        .collect();
    let rest_of_written = (1.0 - WRITTEN) * best.written * about.weight_of(best.place);
    Ranked {
        by_words: WordHits {
            hits: dedupe_proxy_pointers(hits, top_k),
            asked: asked.len(),
            matched: has.len(),
            coverage,
            in_name,
            whole_name,
        },
        worth: (best_score + rest_of_written) / rarity(total, 1.0),
        lead: alone(&scored[0]) / fourth.max(f32::MIN_POSITIVE),
        is_written: best.written > 0.0,
        is_short,
        is_question: false,
        part: there / all.max(f32::MIN_POSITIVE),
        known: asked.iter().filter(|&&i| having[i] > 0).count(),
        total,
    }
}

/// Adds to each score its [`COMPANY`]. `scored` is sorted, the best first, and stays so.
/// What the index has of the whole file or a part of a document confirms nothing.
fn add_company(scored: &mut [(f32, Candidate)]) {
    let mut of_file: HashMap<&str, Vec<f32>> = HashMap::new();
    for (score, candidate) in scored.iter().filter(|(_, c)| c.place.is_symbol) {
        let path = candidate.place.path;
        of_file.entry(path).or_default().push(*score);
    }
    for (score, candidate) in scored.iter_mut().filter(|(_, c)| c.place.is_symbol) {
        let scores = &of_file[candidate.place.path];
        let is_best = *score == scores[0];
        let best_other = scores.get(usize::from(is_best)).copied();
        *score += COMPANY * best_other.unwrap_or(0.0);
    }
    scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
}

/// `prompt` without what says nothing about the code: hidden comments, as the forms
/// for reports have them to tell how to fill them in, ticked lines ("I searched for
/// similar reports", or what is done of a list), and [web addresses](without_addresses).
///
/// The first line stays as it is. It is the title, or all there is. So does a comment
/// that doesn't begin its line: it can be a part of code (`starts_with("<!--")`).
fn without_form(prompt: &str) -> String {
    let Some((title, mut rest)) = prompt.split_once('\n') else {
        return prompt.to_string();
    };
    let mut text = title.to_string();
    let mut has_end = true;
    while !rest.is_empty() {
        let start = rest.trim_start_matches([' ', '\t']);
        if let Some(comment) = start.strip_prefix("<!--").filter(|_| has_end) {
            if let Some((_, after)) = comment.split_once("-->") {
                rest = after;
                continue;
            }
            // Nor has any later one, so nobody looks for it again.
            has_end = false;
        }
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        rest = after;
        if !is_ticked(line) {
            text.push('\n');
            text.push_str(&without_addresses(line));
        }
    }
    text
}

/// Whether `line` is a done item of a Markdown list: `- [x] …`.
fn is_ticked(line: &str) -> bool {
    let line = line.trim_start();
    let item = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
    item.is_some_and(|item| item.starts_with("[x]") || item.starts_with("[X]"))
}

/// `line` without its web addresses, except right after a quotation mark, where they
/// are mostly a part of code. Of one that says which code is meant, the file and the line stay:
/// `https://…/blob/main/src/cart.rs#L12`, as GitHub and GitLab write them, and
/// `http://localhost:5173/src/cart.ts:12:5` in the trace of a browser.
fn without_addresses(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, after)) = rest.split_once("://") {
        let left = before.strip_suffix("https");
        let left = left.or_else(|| before.strip_suffix("http"));
        // `git+https` is another scheme.
        let is_other = |c: char| c.is_alphanumeric() || "+-._\"'`".contains(c);
        let Some(left) = left.filter(|left| !left.ends_with(is_other)) else {
            text.push_str(before);
            text.push_str("://");
            rest = after;
            continue;
        };
        text.push_str(left);
        let is_end = |c: char| c.is_whitespace() || ")>]}\"'`".contains(c);
        let address = &after[..after.find(is_end).unwrap_or(after.len())];
        // The mark at the end of a sentence isn't a part of the address in it.
        let address = address.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        text.push_str(&file_of_address(address));
        rest = &after[address.len()..];
    }
    text.push_str(rest);
    text
}

/// The file that `address` names, with the line if it has one, or nothing.
fn file_of_address(address: &str) -> String {
    let (path, query) = address.split_at(address.find(['?', '#']).unwrap_or(address.len()));
    let path = path.find('/').map_or("", |host| &path[host..]);
    let line = line_at_start(query).map(|line| format!(":{line}"));
    let written = format!("{path}{}", line.unwrap_or_default());
    let in_repository = written.split_once("/blob/");
    if let Some((_branch, file)) = in_repository.and_then(|(_, file)| file.split_once('/')) {
        return file.to_string();
    }
    let line = lines_in(written.trim_start_matches('/')).into_iter().next();
    line.map_or_else(String::new, |(file, line)| format!("{file}:{line}"))
}

/// Which of `asked` to search for: all, or of many the [`BEST_WORDS`] that say
/// most, in their order there. What the project doesn't have says nothing then.
fn best_words(asked: &[Asked], having: &[u32], rarity: impl Fn(usize) -> f32) -> Vec<usize> {
    let mut best: Vec<usize> = (0..asked.len()).collect();
    if best.len() > BEST_WORDS {
        best.retain(|&i| having[i] > 0);
        let says = |i: usize| asked[i].weight * rarity(i);
        best.sort_by(|&a, &b| says(b).total_cmp(&says(a)));
        best.truncate(BEST_WORDS);
        best.sort_unstable();
    }
    best
}

/// `question` without the name of the `project` where it stands as a name (`FastAPI`).
/// All of the code here belongs to that project, so the name points nowhere.
/// A name that is a plain word stays: in a project `cart` it can be the cart.
fn without_project(question: &str, project: &str) -> String {
    let is_project = |token: &&str| {
        let token = token.trim_matches(NAME_SEPARATORS);
        token.eq_ignore_ascii_case(project) && lone_name(token).is_some()
    };
    // What stands after the name stays, such as the end of the line.
    let without = |token: &'_ str| {
        let name = token.trim_end_matches(|c| !of_a_name(c));
        let start = if is_project(&name) { name.len() } else { 0 };
        token[start..].to_string()
    };
    let tokens = question.split_inclusive(|c| !of_a_name(c));
    tokens.map(without).collect()
}

/// Whether `c` can stand in a written name, such as `Cart::add_item`.
fn of_a_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || NAME_SEPARATORS.contains(&c)
}

/// Why a hit of this search was returned.
pub const WHY_WORDS: &str = "has the question's words";
/// Why a hit was returned whose name stands in the prompt.
pub const WHY_NAMED: &str = "named in the prompt";

fn pointer(record: &Record, score: f32, why: &str) -> Option<RecallResult> {
    let mut hit = record_to_recall_result(record, score)?;
    hit.why = Some(why.to_string());
    Some(hit)
}

fn bm25(candidate: &Candidate, weights: &[f32], average: &[f32; 4]) -> f32 {
    let of_word = |(count, weight): (&[u32; 4], &f32)| {
        let mut weighted = 0.0;
        for field in [NAME, PATH, TEXT, CODE] {
            let length = candidate.lengths[field] as f32 / average[field];
            weighted += FIELD_WEIGHTS[field] * count[field] as f32 / (1.0 - B + B * length);
        }
        weight * weighted / (K1 + weighted)
    };
    candidate.counts.iter().zip(weights).map(of_word).sum()
}

/// What a question is about besides the code that does something.
struct About {
    tests: bool,
    docs: bool,
}

impl About {
    fn of(words: &[String]) -> Self {
        let about = |what: &str| words.iter().any(|word| word.contains(what));
        // As `reduce` leaves "readme" and "guide".
        let tests = ["test", "e2e", "mock", "bench", "demo", "playground"];
        Self {
            tests: tests.into_iter().any(about),
            docs: about("doc") || about("readm") || about("guid"),
        }
    }

    fn weight_of(&self, place: &Place) -> f32 {
        let path = place.path;
        let mut weight = 1.0;
        if !self.tests && is_test(path) {
            weight *= TEST_WEIGHT;
        }
        if !self.docs && is_docs(path) {
            weight *= DOCS_WEIGHT;
        }
        let symbol = place.symbol;
        if symbol.is_empty() {
            weight *= WHOLE_FILE_WEIGHT;
        } else if place.is_symbol && last_name_part(symbol).starts_with(char::is_uppercase) {
            weight *= TYPE_WEIGHT;
        }
        if !is_docs(path) && is_beside_the_program(path) {
            weight *= SIDE_WEIGHT;
        }
        if is_settings(path) {
            weight *= DOCS_WEIGHT;
        }
        if [".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|end| path.ends_with(end))
        {
            weight *= DECLARATION_WEIGHT;
        }
        weight
    }
}

/// Whether a file only tries out what others do: a test, a benchmark, an example.
fn is_test(path: &str) -> bool {
    let path = path.to_lowercase();
    let mut parts = path.split(['/', '\\']);
    let file = parts.next_back().unwrap_or("");
    let stem = file.split('.').next().unwrap_or("");
    parts.any(|dir| {
        matches!(
            dir,
            "test"
                | "tests"
                | "__tests__"
                | "spec"
                | "testdata"
                | "fixtures"
                | "e2e"
                | "mocks"
                | "__mocks__"
                | "benches"
                | "benchmark"
                | "benchmarks"
                | "demo"
                | "demos"
                | "example"
                | "examples"
                | "playground"
                | "playgrounds"
        )
    }) || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || file.contains(".test.")
        || file.contains(".spec.")
}

/// Whether a file belongs to the website or the tools of a project.
fn is_beside_the_program(path: &str) -> bool {
    let dirs = [
        "doc", "docs", "website", "sandbox", "script", "scripts", "tools",
    ];
    let dir = path.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir);
    dir.split(['/', '\\'])
        .any(|part| dirs.iter().any(|dir| part.eq_ignore_ascii_case(dir)))
}

fn is_docs(path: &str) -> bool {
    ends_in(path, &["md", "mdx", "rst", "txt"])
}

/// Whether a file tells of the work on the project and not of what it does. The
/// form for a bug report links to such a file, and its headings, such as "Issues"
/// and "Bug Fixes", have words of every report. Beside a prompt they are no help.
fn is_about_the_work(path: &str) -> bool {
    let (dir, file) = path.rsplit_once(['/', '\\']).unwrap_or(("", path));
    let stem = file.split('.').next().unwrap_or("").to_lowercase();
    let anywhere = ["changelog", "contributing", "code_of_conduct"];
    // Elsewhere these can be pages about a part of the program.
    let at_the_root = ["changes", "history", "releases"];
    is_docs(path)
        && (anywhere.contains(&stem.as_str())
            || (dir.is_empty() && at_the_root.contains(&stem.as_str())))
}

fn is_settings(path: &str) -> bool {
    ends_in(path, &["json", "toml", "yaml", "yml"])
}

fn ends_in(path: &str, endings: &[&str]) -> bool {
    let ending = path.rsplit('.').next().unwrap_or("");
    endings.iter().any(|one| ending.eq_ignore_ascii_case(one))
}

/// The places that have one of `names`, for each name those of the type or
/// module that stands before it, if there are any. Each by its number.
fn named(places: &[Place], names: &[&str]) -> Vec<Vec<usize>> {
    let own: Vec<&str> = names.iter().map(|name| last_name_part(name)).collect();
    let mut having: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
    if !names.is_empty() {
        for (at, place) in places.iter().enumerate() {
            let symbol = last_name_part(place.symbol);
            for (having, name) in having.iter_mut().zip(&own) {
                if symbol.eq_ignore_ascii_case(name) {
                    having.push(at);
                }
            }
        }
    }
    let mut hits = Vec::new();
    for ((written, name), having) in names.iter().zip(own).zip(having) {
        let owner = &written[..written.len() - name.len()];
        let owner = last_name_part(owner.trim_end_matches(NAME_SEPARATORS));
        // `os.path.join` is not the `join` of this project. But before a name
        // that isn't a plain word there may be a variable: `user.full_name`.
        let must_be_of = !owner.is_empty() && lone_name(name).is_none();
        let of = |place: &Place| {
            let path = place.path.split(['/', '\\', '.']);
            let mut parts = place.symbol.split(NAME_SEPARATORS).chain(path);
            !owner.is_empty() && parts.any(|part| part.eq_ignore_ascii_case(owner))
        };
        let mut seen = HashSet::new();
        let mut found = having;
        found.retain(|&at| seen.insert((places[at].path, places[at].symbol)));
        let no_test = |place: &Place| !is_test(place.path);
        if must_be_of && !found.iter().any(|&at| of(&places[at])) {
            continue;
        }
        for better in [&of as &dyn Fn(&Place) -> bool, &no_test] {
            if found.iter().any(|&at| better(&places[at])) {
                found.retain(|&at| better(&places[at]));
            }
        }
        if found.len() <= MOST_OF_ONE_NAME {
            hits.push(found);
        }
    }
    hits
}

/// The functions and types that `lines` are in, each by its number.
fn at_lines(starts: &Starts, lines: &[(&str, usize)]) -> HashSet<usize> {
    let file_name = |path: &str| parts_from_end(path).next().map(str::to_lowercase);
    // A log can have thousands of lines, and a project thousands of files.
    let mut of_name: HashMap<Option<String>, Vec<&str>> = HashMap::new();
    for path in starts.keys() {
        of_name.entry(file_name(path)).or_default().push(path);
    }
    let at_line = |(written, line): &(&str, usize)| {
        let paths = of_name.get(&file_name(written))?;
        let of_file = starts.get(file_meant(paths, written)?)?;
        let before = of_file.iter().filter(|(start, _)| start <= line);
        before.max_by_key(|(start, _)| *start).map(|(_, i)| *i)
    };
    lines.iter().filter_map(at_line).collect()
}

/// The folders and the file of `path`, the file first.
fn parts_from_end(path: &str) -> impl Iterator<Item = &str> + Clone {
    let parts = path.rsplit(['/', '\\']);
    parts.filter(|part| !matches!(*part, "" | "."))
}

/// Folders that hold the packages of others, and with them maybe this project as
/// it is installed.
const OF_PACKAGES: [&str; 6] = [
    "site-packages",
    "dist-packages",
    "node_modules",
    "registry",
    "rustc",
    "mod",
];

/// The one of `paths` that has most of the end of `written`. That can be a part
/// of it (`cart.py`), or the file as it is installed elsewhere
/// (`/usr/lib/python3/shop/cart.py`).
fn file_meant<'a>(paths: &[&'a str], written: &str) -> Option<&'a str> {
    let of_others = parts_from_end(written).any(|part| OF_PACKAGES.contains(&part));
    let mut best = ((0, false, false), None);
    for path in paths {
        let both = parts_from_end(path).zip(parts_from_end(written));
        let same = both.take_while(|(a, b)| a.eq_ignore_ascii_case(b));
        let same: Vec<&str> = same.map(|(part, _)| part).collect();
        let is_all_of = |path: &str| same.len() == parts_from_end(path).count();
        let (whole, is_end) = (is_all_of(path), is_all_of(written));
        // Every package has a `src/lib.rs`: only a folder of its own tells which.
        let mut folders = same.iter().skip(1);
        let has_folder = folders.any(|folder| !matches!(*folder, "src" | "lib" | "dist"));
        let fits = has_folder || ((whole || is_end) && !of_others);
        let fit = (same.len(), whole, is_end);
        if same.is_empty() || !fits || fit < best.0 {
            continue;
        }
        // Two that fit equally well don't say which is meant.
        best = (fit, (fit > best.0).then_some(*path));
    }
    best.1
}

/// The files and lines written in `text`, as compilers, traces and links have
/// them: `src/cart.rs:12`, `cart.py", line 12`, `cart.js#L12`, `Cart.cs(12)`.
fn lines_in(text: &str) -> Vec<(&str, usize)> {
    const IN_PATHS: [char; 7] = ['_', '-', '.', '/', '\\', '+', '@'];
    let in_path = |c: char| c.is_alphanumeric() || IN_PATHS.contains(&c);
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(in_path) {
        let end = rest[start..].find(|c| !in_path(c));
        let (path, after) = rest[start..].split_at(end.unwrap_or(rest.len() - start));
        rest = after;
        let ending = path.rsplit_once('.').map_or("", |(_, ending)| ending);
        // `10.0.0.1:8080` is no file.
        let is_ending = ending.starts_with(char::is_alphabetic);
        if !is_ending || !ending.chars().all(char::is_alphanumeric) {
            continue;
        }
        lines.extend(line_at_start(after).map(|line| (path, line)));
    }
    lines
}

/// The number of the line that `text` begins with, after a path.
fn line_at_start(text: &str) -> Option<usize> {
    // As a web server names a file: `cart.ts?t=1767000000:12:5`.
    let text = text.strip_prefix('?').map_or(text, |query| {
        let end = query.find(|c: char| ":#?".contains(c) || c.is_whitespace());
        end.map_or("", |end| &query[end..])
    });
    let mark = [": line ", ":line ", ":", "#L", "("];
    let number = mark.iter().find_map(|mark| text.strip_prefix(mark));
    let number = number.or_else(|| {
        let text = text.trim_start_matches(['"', '\'', '`', ')', ',']);
        [" line ", " on line ", " at line "]
            .iter()
            .find_map(|mark| text.strip_prefix(mark))
    })?;
    let end = number.find(|c: char| !c.is_ascii_digit());
    number[..end.unwrap_or(number.len())].parse().ok()
}

/// The names of functions and types written in `prompt`, as they stand there.
fn names_in(prompt: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for token in prompt.split(|c| !of_a_name(c)) {
        let token = token.trim_matches(NAME_SEPARATORS);
        if names.len() < MAX_WORDS && lone_name(token).is_some() && !names.contains(&token) {
            names.push(token);
        }
    }
    names
}

/// The words of what a question asks for, each as much as the others.
fn equally(question: &str) -> Vec<Asked> {
    let words = words_to_ask(question).into_iter();
    words.map(|word| Asked { word, weight: 1.0 }).collect()
}

/// The words of a prompt, each with how much it counts: more if it comes often,
/// and more in the title and in what the text asks for. That part alone wouldn't
/// do: a bug report asks for nothing, and ends with version numbers.
fn weighed(text: &str) -> Vec<Asked> {
    let mut asked: Vec<Asked> = Vec::new();
    let mut numbers: HashMap<String, usize> = HashMap::new();
    let mut times: Vec<f32> = Vec::new();
    each_plain_word(text, |word| {
        if FILLER.contains(&word.as_str()) {
            return;
        }
        reduce(word);
        if let Some(&i) = numbers.get(word.as_str()) {
            times[i] += 1.0;
        } else {
            numbers.insert(word.clone(), asked.len());
            times.push(1.0);
            asked.push(Asked {
                word: word.clone(),
                weight: 0.0,
            });
        }
    });
    for (asked, times) in asked.iter_mut().zip(times) {
        asked.weight = 1.0 + times.ln();
    }
    // The first line that says something.
    let title = text.lines().map(question_words).find(|w| w.len() >= 2);
    for part in [title.unwrap_or_default(), words_to_ask(text)] {
        for i in part.iter().filter_map(|word| numbers.get(word)) {
            asked[*i].weight += STRESSED;
        }
    }
    asked
}

fn is_question(sentence: &str) -> bool {
    sentence.ends_with(['?', '？', '؟'])
}

/// The words of what a text asks for: those of its questions if it has any.
/// What stands beside them ("Answer in two sentences. Name each file.") says
/// how to answer, and a story before them has words of everything.
///
/// Of a long text without a question only the last sentences.
fn words_to_ask(text: &str) -> Vec<String> {
    let questions = sentences(text).into_iter().filter(|s| is_question(s));
    let questions: Vec<&str> = questions.collect();
    let mut words = question_words(&questions.join(" "));
    words.truncate(MAX_WORDS);
    if words.len() >= 2 {
        return words;
    }
    let mut words = question_words(text);
    if words.len() <= MAX_WORDS {
        return words;
    }
    // A log can be one sentence without end, so only so many letters of it.
    let last = text.char_indices().rev().nth(1_000);
    let last = &text[last.map_or(0, |(at, _)| at)..];
    let mut from = last.len();
    for sentence in sentences(last).into_iter().rev() {
        from -= sentence.len();
        words = first_words(&last[from..], usize::MAX);
        if words.len() >= ENOUGH_WORDS {
            break;
        }
    }
    words.drain(..words.len().saturating_sub(MAX_WORDS / 2));
    words
}

/// The sentences and lines of `text`, all of it.
fn sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        // `?` in an address and `.` in a name end nothing; the marks of
        // Chinese and Japanese need no space after them.
        let ends_word = chars.peek().map_or(true, |(_, next)| {
            next.is_whitespace() || matches!(next, '"' | '\'' | ')' | '*' | '`')
        });
        let ends = match c {
            '\n' | '。' | '！' | '？' => true,
            '.' | '!' | '?' | '؟' => ends_word,
            _ => false,
        };
        if ends {
            let next = at + c.len_utf8();
            sentences.push(&text[start..next]);
            start = next;
        }
    }
    sentences.push(&text[start..]);
    sentences
}

/// The words of a question that say what it is about, each once, as
/// [`each_word`] gives them. Of a long text only one more than [`MAX_WORDS`],
/// which tells that it is long.
fn question_words(question: &str) -> Vec<String> {
    first_words(question, MAX_WORDS + 1)
}

fn first_words(question: &str, most: usize) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    each_plain_word(question, |word| {
        if words.len() == most || FILLER.contains(&word.as_str()) {
            return;
        }
        reduce(word);
        if !words.iter().any(|w| w == word) {
            words.push(word.clone());
        }
    });
    words
}

/// Call `use_word` with each word of `text`: names split into their parts,
/// lowercase, and without the endings of [`reduce`]. The index has the words as this
/// gives them: see [`word_table`](super::word_table).
pub(super) fn each_word(text: &str, mut use_word: impl FnMut(&str)) {
    each_plain_word(text, |word| {
        reduce(word);
        use_word(word);
    });
}

/// `name`, one word, as the index has it.
pub(super) fn as_in_index(name: &str) -> String {
    let mut words = String::new();
    each_word(name, |word| words.push_str(word));
    words
}

/// `SessionStore.save_all2` is session, store, save, all: a change from small
/// to capital letters starts a word, and so does the last capital of several
/// (`HTTPServer`). Numbers and single letters aren't words.
fn each_plain_word(text: &str, mut use_word: impl FnMut(&mut String)) {
    let mut word = String::new();
    let mut end = |word: &mut String| {
        if word.chars().nth(1).is_some() {
            use_word(word);
        }
        word.clear();
    };
    let mut chars = text.chars().peekable();
    let mut previous = ' ';
    while let Some(c) = chars.next() {
        if !c.is_alphabetic() {
            end(&mut word);
        } else {
            let next_is_small = chars.peek().is_some_and(|n| n.is_lowercase());
            if c.is_uppercase()
                && (previous.is_lowercase() || (previous.is_uppercase() && next_is_small))
            {
                end(&mut word);
            }
            word.extend(c.to_lowercase());
        }
        previous = c;
    }
    end(&mut word);
}

/// Take off the endings that make one English word several: plural, "-ing"
/// and "-ed". Both sides go through this, so what is left needn't be a word.
fn reduce(word: &mut String) {
    if word.len() < 4 || !word.is_ascii() {
        return;
    }
    if word.len() > 4 && (word.ends_with("ies") || word.ends_with("ie")) {
        // "queries" is "query", and "cookies" is "cookie".
        word.truncate(word.rfind("ie").unwrap_or(word.len()));
        word.push('y');
    } else if ["sses", "ches", "shes", "xes"]
        .iter()
        .any(|e| word.ends_with(e))
    {
        word.truncate(word.len() - 2);
    } else if word.ends_with('s') && !["ss", "us", "is"].iter().any(|e| word.ends_with(e)) {
        word.pop();
    }
    if let Some(ending) = ["ing", "ed"].into_iter().find(|e| word.ends_with(e)) {
        if word.len() - ending.len() >= 3 {
            word.truncate(word.len() - ending.len());
        }
    }
    if word.len() > 3 && word.ends_with('e') {
        word.pop();
    }
    // "running" is "run" and "called" is "call".
    let bytes = word.as_bytes();
    if let [.., a, b] = bytes {
        if word.len() > 3 && a == b && !matches!(b, b'l' | b's' | b'z') {
            word.pop();
        }
    }
}

/// Words that say nothing about what is looked for.
const FILLER: &[&str] = &[
    "about", "after", "again", "all", "also", "an", "and", "another", "any", "are", "as", "ask",
    "asks", "at", "be", "before", "but", "by", "can", "could", "did", "do", "does", "each",
    "explain", "find", "for", "from", "get", "gets", "give", "go", "goes", "going", "got", "had",
    "happen", "happens", "has", "have", "here", "how", "if", "in", "into", "is", "it", "its",
    "just", "know", "let", "like", "look", "made", "make", "many", "me", "more", "most", "my",
    "need", "no", "not", "now", "of", "on", "one", "only", "or", "other", "our", "please",
    "question", "same", "say", "see", "should", "show", "shows", "so", "some", "such", "tell",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "thing", "think",
    "this", "through", "to", "under", "until", "up", "use", "used", "uses", "want", "was", "way",
    "we", "were", "what", "when", "where", "which", "while", "who", "why", "will", "with", "work",
    "working", "works", "would", "yes", "you", "your",
];

#[cfg(test)]
mod tests {
    use super::super::TABLE_CODE_PROXIES;
    use super::*;
    use serde_json::json;

    fn words_of(text: &str) -> Vec<String> {
        let mut words = Vec::new();
        each_word(text, |word| words.push(word.to_string()));
        words
    }

    fn proxy(path: &str, symbol: &str, text: &str) -> Record {
        let head = format!("shop > {path} > {symbol}");
        Record::new(
            TABLE_CODE_PROXIES,
            json!({
                "path": path, "symbol": symbol, "line_start": 7, "kind": "symbol",
                "proxy_text": format!("{head}\n{text}"),
            }),
        )
    }

    fn found(proxies: Vec<Record>, question: &str) -> WordHits {
        let words = WordTable::of(&proxies);
        let asked = equally(&without_project(question, words.project()));
        rank_all(&proxies, asked, &HashMap::new(), None).by_words
    }

    fn rank_all(
        proxies: &[Record],
        asked: Vec<Asked>,
        written: &HashMap<usize, f32>,
        read: Option<ReadCode>,
    ) -> Ranked {
        let words = WordTable::of(proxies);
        let row_of = |id: &str| proxies.iter().find(|r| r.id.as_str() == id).cloned();
        rank(&words.places(|_| true), asked, written, 5, read, &row_of)
    }

    /// As beside a prompt, with `read` to read the code.
    fn ranked(proxies: Vec<Record>, prompt: &str, read: ReadCode) -> Ranked {
        rank_all(&proxies, weighed(prompt), &HashMap::new(), Some(read))
    }

    /// The paths of the places that have one of `names`.
    fn named(proxies: &[Record], names: &[&str]) -> Vec<String> {
        let words = WordTable::of(proxies);
        let places = words.places(|_| true);
        let named = super::named(places.all(), names).concat().into_iter();
        named.map(|i| places.all()[i].path.to_string()).collect()
    }

    fn names(hits: &WordHits) -> Vec<&str> {
        hits.hits
            .iter()
            .filter_map(|hit| hit.symbol.as_deref())
            .collect()
    }

    #[test]
    fn names_are_split_into_words() {
        assert_eq!(words_of("SessionCookieStore"), ["session", "cooky", "stor"]);
        assert_eq!(words_of("parse_HTTPRequest2"), ["pars", "http", "request"]);
        assert_eq!(words_of("a b_c"), Vec::<String>::new());
        // No English endings in other languages, and no cut inside a letter.
        assert_eq!(
            words_of("Größenänderung прочитал"),
            ["größenänderung", "прочитал"]
        );
    }

    #[test]
    fn forms_of_one_word_meet() {
        for (one, other) in [
            ("file", "files"),
            ("save", "saved"),
            ("run", "running"),
            ("call", "called"),
            ("query", "queries"),
            ("cookie", "cookies"),
            ("class", "classes"),
            ("cache", "caches"),
            ("change", "changing"),
            ("register", "registered"),
        ] {
            assert_eq!(words_of(one), words_of(other), "{one}, {other}");
        }
        for (one, other) in [("process", "proces"), ("status", "statu"), ("red", "r")] {
            assert_ne!(words_of(one), words_of(other), "{one}, {other}");
        }
    }

    #[test]
    fn a_question_finds_the_name_that_has_its_words() {
        let proxies = vec![
            proxy("src/cart.rs", "Cart::total", "fn total(&self) -> Money"),
            proxy(
                "src/session.rs",
                "SessionCookieStore::save",
                "fn save(&self, session: &Session)",
            ),
            proxy("src/session.rs", "Session::user", "fn user(&self) -> User"),
        ];
        let hits = found(proxies, "Where is the session cookie saved?");
        assert_eq!(names(&hits)[0], "SessionCookieStore::save");
        assert_eq!((hits.asked, hits.matched, hits.in_name), (3, 3, true));
        assert!(hits.coverage > 0.99 && hits.is_clear());
    }

    /// A project with the places of `more`, and enough others that no word is
    /// in most of it.
    fn shop(more: Vec<Record>) -> Vec<Record> {
        let mut all = vec![
            proxy("src/cart.rs", "Cart::total", "fn total(&self) -> Money"),
            proxy("src/stock.rs", "reserve", "fn reserve(item: u64)"),
            proxy("src/mail.rs", "send_receipt", "fn send_receipt(to: &str)"),
            proxy("src/tax.rs", "rate_of", "fn rate_of(land: &str) -> f32"),
            proxy("src/log.rs", "rotate", "fn rotate()"),
        ];
        all.extend(more);
        all
    }

    #[test]
    fn a_long_question_is_clear_by_the_number_of_words_that_meet() {
        let story = "A customer in Norway wrote yesterday evening, quite angry. They bought \
                     two chairs, one arrived broken, and support promised money back within \
                     a week.";
        let refund = |what: &str| {
            let text = format!("fn refund_order(id: u64)\n{what}");
            shop(vec![proxy("src/orders.rs", "refund_order", &text)])
        };
        let money_back = "Give the money of a broken item back.";
        // Its whole name, and one word more.
        let question =
            format!("{story} Find where we refund the order so that the amount is right.");
        let hits = found(refund("The amount goes to the card."), &question);
        assert_eq!(names(&hits)[0], "refund_order");
        assert_eq!((hits.matched, hits.whole_name), (3, true), "{hits:?}");
        assert!(hits.coverage < 0.5 && hits.is_clear(), "{hits:?}");
        // Four of its words, but not the whole name.
        let hits = found(
            refund(money_back),
            &format!("{story} Check that the refund is right if only one item is broken."),
        );
        assert!(!hits.whole_name && hits.matched >= 4, "{hits:?}");
        assert!(hits.is_clear(), "{hits:?}");
        // The story alone is about no place.
        assert!(!found(refund(money_back), story).is_clear());
        // One word of a name is not the name.
        let hits = found(
            shop(vec![]),
            &format!("{story} Check how long the rotate log is."),
        );
        assert!(!hits.whole_name && !hits.is_clear(), "{hits:?}");
    }

    #[test]
    fn the_code_says_which_of_similar_names_is_meant() {
        let places = || {
            shop(vec![
                proxy("src/reset.rs", "order_hash_value", "fn order_hash_value()"),
                proxy("src/orders.rs", "check_order", "fn check_order(hash: &str)"),
            ])
        };
        let question = "how is the hash of an order renewed at payment?";
        assert_eq!(
            names(&found(places(), question))[0],
            "order_hash_value",
            "by the names alone"
        );
        let with_code = |code: &str| {
            let mut asked_for = Vec::new();
            let mut read = |places: &[&Place]| -> Vec<String> {
                asked_for = places.iter().map(|p| p.symbol.to_string()).collect();
                let of = |p: &&Place| match p.symbol {
                    "check_order" => code.to_string(),
                    _ => String::new(),
                };
                places.iter().map(of).collect()
            };
            let ranked = ranked(places(), question, &mut read);
            assert_eq!(asked_for, ["order_hash_value", "check_order"]);
            ranked
        };
        let ranked = with_code("if payment.done { hash = renew(hash) }");
        assert_eq!(names(&ranked.by_words)[0], "check_order");
        assert!(ranked.is_clear(), "{ranked:?}");
        // What the index has of it stays apart from what its code has.
        assert_eq!(ranked.by_words.matched, 2);
        let without = with_code("");
        assert_eq!(names(&without.by_words)[0], "order_hash_value");
        assert!(without.worth < ranked.worth);
    }

    #[test]
    fn with_the_code_read_the_best_hit_must_stand_out() {
        let clear = |in_name, is_written, worth, lead| {
            let by_words = WordHits {
                in_name,
                ..Default::default()
            };
            let ranked = Ranked {
                by_words,
                worth,
                lead,
                is_written,
                total: MANY_PLACES,
                ..Default::default()
            };
            ranked.is_clear()
        };
        assert!(clear(true, false, 0.7, 1.2) && clear(false, true, 0.7, 1.2));
        assert!(!clear(true, false, 1.1, 1.1) && !clear(true, false, 0.6, 1.2));
        // None of the words is in its name, so they must be worth more.
        assert!(!clear(false, false, 0.9, 1.2) && clear(false, false, 1.1, 1.2));
        // A short text needs more, and a place that has a good part of it.
        let clear_of = |asked, total, in_name, worth, part, is_question| {
            let by_words = WordHits {
                in_name,
                asked,
                ..Default::default()
            };
            let ranked = Ranked {
                by_words,
                worth,
                part,
                lead: 1.2,
                is_written: false,
                is_short: true,
                is_question,
                known: asked,
                total,
            };
            ranked.is_clear()
        };
        let clear = |in_name, worth, part, is_question| {
            clear_of(FEW_WORDS, 3_000.0, in_name, worth, part, is_question)
        };
        assert!(clear(true, 0.9, 0.3, false) && clear(false, 1.05, 0.3, false));
        assert!(!clear(true, 0.8, 0.3, false) && !clear(false, 1.0, 0.3, false));
        assert!(clear(true, 0.7, 0.3, true) && clear(false, 1.0, 0.3, true));
        assert!(!clear(true, 0.9, 0.15, false) && !clear(true, 0.9, 0.15, true));
        // Of very few words, each must say more.
        for (is_question, for_four, for_three) in [(false, 0.86, 1.03), (true, 0.69, 0.83)] {
            let clear = |asked, worth| clear_of(asked, 3_000.0, true, worth, 0.9, is_question);
            assert!(clear(4, for_four) && clear(3, for_three));
            assert!(!clear(4, for_four - 0.02) && !clear(3, for_three - 0.02));
        }
        // In a small project a smaller part is enough.
        assert!(!Ranked::default().is_clear());
        let parts = [
            (0.0, 0.11),
            (100.0, 0.11),
            (283.0, 0.16),
            (MANY_PLACES, 0.21),
        ];
        for (total, part) in parts {
            assert!(clear_of(4, total, true, 0.86, part, false), "{total}");
            assert!(!clear_of(4, total, true, 0.84, part, false), "{total}");
            assert!(
                !clear_of(4, total, true, 0.9, part - 0.02, false),
                "{total}"
            );
        }
        // The same in five files: none of them is the one meant. In one file
        // they are all about it.
        let clear = |same: &dyn Fn(usize) -> Record, many: usize| {
            let mut nothing = |places: &[&Place]| vec![String::new(); places.len()];
            let mut places: Vec<Record> = (0..many).map(same).collect();
            places.extend(others(200));
            ranked(places, "load the order list", &mut nothing).is_clear()
        };
        let files = |i| proxy(&format!("src/{i}.rs"), "load_order_list", "");
        assert!(clear(&files, 4) && !clear(&files, 5));
        let types = ["Shop", "Mail", "Post", "Page", "Json"];
        let types = |i: usize| proxy("src/load.rs", &format!("{}::load_order_list", types[i]), "");
        assert!(clear(&types, 5));
    }

    #[test]
    fn in_a_small_project_most_words_of_a_report_can_be_nowhere() {
        let report = "`cargo test` fails: the cart shows a wrong total after an order in euro. \
                      Find the cause and repair it.";
        let clear = |more: usize, prompt: &str| {
            let mut nothing = |places: &[&Place]| vec![String::new(); places.len()];
            let places = shop(others(more).collect());
            let ranked = ranked(places, prompt, &mut nothing);
            assert_eq!(names(&ranked.by_words)[0], "Cart::total");
            ranked.is_clear()
        };
        assert!(clear(0, report) && clear(400, report) && !clear(1_000, report));
        // One word that is there by chance is not enough in either.
        let chance = "write down in total how many hours we spent on this last month, please";
        assert!(!clear(0, chance) && !clear(1_000, chance));
    }

    #[test]
    fn words_of_another_script_make_no_text_long() {
        let ranked = |prompt: &str| {
            let mut nothing = |places: &[&Place]| vec![String::new(); places.len()];
            let save = proxy("src/snapshot.rs", "snapshot", "");
            ranked(others(900).chain([save]).collect(), prompt, &mut nothing)
        };
        // "Thanks, it all works well now. Before lunch please make a small snapshot of
        // the whole old database, and then write our boss a short letter about it."
        let remark = "Спасибо, теперь всё хорошо работает. Перед обедом сделай пожалуйста \
                      небольшой snapshot всей старой базы, потом напиши нашему начальнику \
                      короткое письмо об этом.";
        assert!(question_words(remark).len() > SHORT);
        let found = ranked(remark);
        assert_eq!(names(&found.by_words)[0], "snapshot");
        assert!(found.worth > WORTH && found.is_short && !found.is_clear());
    }

    #[test]
    fn a_file_that_has_all_the_best_places_isnt_enough_to_stand_out() {
        let nothing = |places: &[&Place]| vec![String::new(); places.len()];
        let clear = |elsewhere: usize| {
            let mut read = nothing;
            let same = "load_order_list_page";
            let load = |i: usize| proxy("src/load.rs", &format!("{}::{same}", name(i)), "");
            let other = |i: usize| proxy(&format!("src/{i}.rs"), same, "");
            let mut places: Vec<Record> = (0..LOOK_INTO + 5).map(load).collect();
            places.extend((0..elsewhere).map(other));
            places.extend(others(3_000));
            // The one with a comment about it is the best.
            let comment = "Load the page of the order list.";
            places.push(proxy("src/load.rs", same, comment));
            ranked(places, "load the order list page", &mut read).is_clear()
        };
        assert!(clear(3) && !clear(4));
    }

    #[test]
    fn a_search_knows_how_many_of_its_words_are_nowhere() {
        let places = || {
            let save = proxy("src/session.py", "SessionCookieStore.save", "");
            others(60).chain([save]).collect::<Vec<_>>()
        };
        let foreign = "alpha bravo delta echo foxtrot golf hotel india juliet kilo lima mike \
                       oscar papa quebec romeo sierra tango uniform victor whiskey yankee zulu";
        let question = format!("session save {foreign}");
        assert!(question_words(&question).len() > BEST_WORDS);
        let hits = found(places(), &question);
        assert_eq!(hits.asked, question_words(&question).len());
        assert!(!hits.is_clear(), "{hits:?}");
        assert!(found(places(), "session save").is_clear());
    }

    #[test]
    fn a_word_of_the_code_alone_counts_no_more_than_others() {
        let worth = |prompt: &str| {
            let mut read = |places: &[&Place]| {
                let code = |place: &&Place| match place.symbol {
                    "check_order" => "again = retry(order)".to_string(),
                    _ => String::new(),
                };
                places.iter().map(code).collect()
            };
            let order = proxy("src/orders.rs", "check_order", "");
            let places = others(3_000).chain([order]).collect();
            ranked(places, prompt, &mut read).worth
        };
        let once = worth("Check the order, retry");
        let often = worth("Check the order, retry, retry, retry, retry, retry, retry, retry");
        assert!(once > 0.0 && often <= once * 1.01, "{once} {often}");
    }

    /// So many places that have none of the words the tests ask for, as most of a
    /// project hasn't.
    fn others(number: usize) -> impl Iterator<Item = Record> {
        let method = |i| format!("{0}::print_{0}_twice", name(i));
        (0..number).map(move |i| proxy("src/x.rs", &method(i), ""))
    }

    /// A name of letters alone, another for each number.
    fn name(number: usize) -> String {
        let letter = |n: usize| char::from(b'a' + (n % 26) as u8);
        format!("Q{}{}", letter(number / 26), letter(number))
    }

    #[test]
    fn of_two_methods_with_one_name_the_code_of_both_is_read() {
        let method = |line: u64| {
            let mut place = proxy("src/store.rs", "save", "fn save(&self)");
            place.data["line_start"] = json!(line);
            place
        };
        let mut read = |places: &[&Place]| -> Vec<String> {
            let of = |p: &&Place| match p.line {
                20 => "fn save(&self) { sync_log(); }".to_string(),
                _ => String::new(),
            };
            places.iter().map(of).collect()
        };
        let places = shop(vec![method(3), method(20)]);
        let ranked = ranked(places, "how does save sync the log?", &mut read);
        assert_eq!(ranked.by_words.hits[0].line_start, Some(20));
    }

    #[test]
    fn only_the_code_of_the_place_itself_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let data = "9 ".repeat(LONGEST_LINE);
        let source = format!(
            "import os\ndef one():\n    first()\n    {data}\n    last()\n\n\
             # What two does.\ndef two():\n    more()\n"
        );
        std::fs::write(dir.path().join("a.py"), &source).unwrap();
        std::fs::write(dir.path().join("changed.py"), &source).unwrap();
        let at = |path: &str, name: &str, line: u64, kind: &str| {
            let mut place = proxy(path, name, "");
            place.data["line_start"] = json!(line);
            place.data["kind"] = json!(kind);
            place
        };
        let places = [
            at("a.py", "two", 8, "symbol"),
            at("a.py", "one", 2, "symbol"),
            at("a.py", "one", 0, "symbol"),
            at("a.py", "one", 900, "symbol"),
            at("a.py", "one", 2, "file"),
            at("changed.py", "one", 2, "symbol"),
            at("gone.py", "one", 2, "symbol"),
        ];
        let unchanged = ["a.py", "gone.py"].map(str::to_string).into();
        let next = |_: &str, line: Option<usize>| (line < Some(8)).then_some(8);
        // In the order of the files, as they come here.
        let words = WordTable::of(&places);
        let places = words.places(|_| true);
        let places: Vec<&Place> = places.all().iter().collect();
        let code = read_code(dir.path(), &places, &unchanged, next);
        assert_eq!(code[0], "def two():\n    more()");
        assert_eq!(code[1], "def one():\n    first()\n    last()");
        assert!(code[2..].iter().all(String::is_empty), "{:?}", &code[2..]);
    }

    #[test]
    fn the_name_of_the_project_points_nowhere() {
        let proxies = |project: &str| -> Vec<Record> {
            let named = |mut r: Record| {
                let text = r.data["proxy_text"].as_str().unwrap();
                r.data["proxy_text"] = json!(text.replacen("shop", project, 1));
                r
            };
            let own = proxy("src/app.rs", "WebShop", "The web shop itself.");
            shop(vec![own]).into_iter().map(named).collect()
        };
        let asked = "In WebShop, who may do that? WebShop::total or `WebShop`.";
        assert_eq!(
            without_project(asked, "webshop"),
            "In , who may do that? WebShop::total or ``."
        );
        // The end of a line stays the end of the title.
        let title = without_project("Slow WebShop\nIt takes a minute", "webshop");
        assert_eq!(title, "Slow \nIt takes a minute");
        assert_eq!(without_project(asked, "other"), asked);
        assert_eq!(without_project("the cart", "cart"), "the cart");
        assert!(found(proxies("other"), "What is WebShop?").is_clear());
        assert!(!found(proxies("webshop"), "What is WebShop?").is_clear());
        // Its name in every path doesn't count either.
        let parts = |number: usize| {
            let part = |i| proxy(&format!("webshop/part{i}.rs"), &format!("Part{i}"), "");
            (0..number).map(part).collect::<Vec<_>>()
        };
        let hits = found(parts(30), "is webshop part of a chain?");
        assert_eq!((hits.matched, hits.is_clear()), (0, false), "{hits:?}");
        // In a new project everything can be everywhere.
        assert!(found(parts(2), "is this a webshop part?").is_clear());
        assert!(found(parts(1), "is this a webshop part?").is_clear());
    }

    #[test]
    fn of_a_text_with_a_question_only_that_counts() {
        let story: String = (0..60)
            .map(|i| {
                let letter = |n: usize| char::from(b'a' + (n % 26) as u8);
                format!("Word{}{}ow is here. ", letter(i), letter(i / 26 + i))
            })
            .collect();
        let asked = |text: &str| words_to_ask(text).join(" ");
        assert!(question_words(&story).len() > MAX_WORDS);
        let question = "Where is the session cookie saved?";
        for text in [
            format!("{story}\n{question}"),
            format!("{question} {story}"),
            format!("{story} (**{question}**) {story} GET /shop?page=2 done"),
        ] {
            assert_eq!(asked(&text), "session cooky sav", "{text}");
        }
        assert_eq!(
            asked(&format!("{story}。session cookie 保存在哪里？好")),
            "session cooky 保存在哪里"
        );
        // Nothing is asked, so what comes last is taken.
        let task = format!("{story} Repair how the session cookie is saved. Thanks!");
        assert_eq!(asked(&task), "repair session cooky sav thank");
        let task = format!("{story} Repair the lost session cookie.");
        assert_eq!(asked(&task), "repair lost session cooky");
        // A log can be one long line.
        assert_eq!(words_to_ask(&story.replace('.', ",")).len(), MAX_WORDS / 2);
        // Letters of several bytes aren't cut.
        assert!(!asked(&"ที่ไหน มีอะไร ".repeat(400)).is_empty());
        // A short text counts as a whole if its question alone says nothing.
        assert_eq!(asked("Orders are lost. Why?"), "order lost");
        assert_eq!(
            asked("Repair the cookie. Keep it short."),
            "repair cooky keep short"
        );
        let with_wishes =
            format!("{question} Name each file and function. Write at most 100 words.");
        assert_eq!(asked(&with_wishes), "session cooky sav");
    }

    #[test]
    fn of_a_long_text_title_request_and_repeated_words_count_most() {
        let log: String = (0..80).map(|i| format!("{} is here.\n", name(i))).collect();
        let weight = |text: &str, word: &str| {
            let asked = weighed(text);
            asked.iter().find(|a| a.word == word).unwrap().weight
        };
        // The first line says nothing.
        let text =
            format!("Hi!\nCart loses items\n\n{log}\nRepair how the order is saved. It ends.");
        for (word, expected) in [
            ("cart", 1.0 + STRESSED),
            ("item", 1.0 + STRESSED),
            ("order", 1.0 + STRESSED),
            ("hi", 1.0),
            ("qab", 1.0),
        ] {
            assert_eq!(weight(&text, word), expected, "{word}");
        }
        let twice = format!("{text} {text}");
        assert_eq!(weight(&twice, "qab"), 1.0 + 2f32.ln());
        // A question is the request, wherever it stands.
        let text = format!("Cart loses items\n{log}\nWhere is the cart saved?\n{log}\nThe end.");
        assert_eq!(weight(&text, "cart"), 1.0 + 2f32.ln() + 2.0 * STRESSED);
        assert_eq!(weight(&text, "sav"), 1.0 + STRESSED);
        assert_eq!(weight(&text, "end"), 1.0);
        // All of a short text is title and request.
        assert_eq!(weight("cart item", "cart"), weight("cart item", "item"));
        assert!(weighed("").is_empty() && weighed("is it that?").is_empty());
    }

    #[test]
    fn of_many_words_those_that_say_most_are_searched_for() {
        let word = |(i, weight): (usize, f32)| Asked {
            word: name(i),
            weight,
        };
        let asked = |number: usize| -> Vec<Asked> {
            let weight = |i| if i == 3 { 5.0 } else { 1.0 };
            (0..number).map(|i| word((i, weight(i)))).collect()
        };
        let few = asked(BEST_WORDS);
        let having = vec![0; few.len()];
        assert_eq!(best_words(&few, &having, |_| 1.0).len(), few.len());
        // Number 0 is nowhere, and so the rarest. 3 counts more, and of the others
        // the last ones are the rarest.
        let many = asked(BEST_WORDS + 20);
        let having: Vec<u32> = (0..many.len()).map(|i| u32::from(i > 0)).collect();
        let rarity = |i: usize| if i == 0 { 1_000.0 } else { i as f32 };
        let best = best_words(&many, &having, rarity);
        assert_eq!(best.len(), BEST_WORDS);
        assert_eq!(best[0], 20, "{best:?}");
        let best = best_words(&many, &having, |i| 10.0 + rarity(i));
        assert_eq!(best[..2], [3, 21], "{best:?}");
    }

    #[test]
    fn a_written_line_is_a_place() {
        let text =
            "at load (/usr/lib/shop/src/cart.js:12:5)\n  File \"src/cart.py\", line 30, in x\n\
                    see https://example.org/blob/1f/src/cart.rs#L7-L9, Cart.cs(4), v1.2 and\n\
                    `cart.go` on line 8; src\\cart.rs:7:1 at 10:30, note: a.b.: 3 cart.js: 9\n\
                    10.0.0.1:8080 app/+page.svelte:3 cart.ts?t=17:12:5, a.md?plain=1#L6 x.py: line 2 y.py?";
        assert_eq!(
            lines_in(text),
            [
                ("/usr/lib/shop/src/cart.js", 12),
                ("src/cart.py", 30),
                ("//example.org/blob/1f/src/cart.rs", 7),
                ("Cart.cs", 4),
                ("cart.go", 8),
                ("src\\cart.rs", 7),
                ("app/+page.svelte", 3),
                ("cart.ts", 12),
                ("a.md", 6),
                ("x.py", 2),
            ]
        );
        assert!(lines_in("").is_empty());

        let paths = [
            "src/cart.rs",
            "src/web/cart.rs",
            "src/web/page.rs",
            "setup.py",
            "src/lib.rs",
            "crates/app/src/lib.rs",
            "crates/app/src/only.rs",
        ];
        let meant = |written: &str| file_meant(&paths, written);
        assert_eq!(meant("page.rs"), Some("src/web/page.rs"));
        assert_eq!(meant("web\\Cart.rs"), Some("src/web/cart.rs"));
        assert_eq!(meant("/usr/lib/web/page.rs"), Some("src/web/page.rs"));
        assert_eq!(meant("/home/me/shop/src/cart.rs"), Some("src/cart.rs"));
        assert_eq!(meant("cart.rs"), None, "two have that name");
        assert_eq!(meant("other/page.rs"), None, "another file");
        assert_eq!(meant("order.rs"), None);
        assert_eq!(meant("src//web/./page.rs"), Some("src/web/page.rs"));
        assert_eq!(meant("src/lib.rs"), Some("src/lib.rs"));
        assert_eq!(meant("/home/me/shop/src/lib.rs"), Some("src/lib.rs"));
        assert_eq!(meant("app/src/lib.rs"), Some("crates/app/src/lib.rs"));
        // The files of other packages.
        assert_eq!(
            meant("/me/.cargo/registry/src/x/tokio-1.36/src/lib.rs"),
            None
        );
        assert_eq!(meant("/home/me/tokio/src/only.rs"), None);
        assert_eq!(meant("/x/site-packages/setup.py"), None);
        let installed = "/x/site-packages/web/page.rs";
        assert_eq!(meant(installed), Some("src/web/page.rs"));

        let starts: Starts = [("src/web/page.rs", vec![(3, 10), (20, 11)])].into();
        let at = |line| at_lines(&starts, &[("page.rs", line)]).into_iter().next();
        assert_eq!(
            [2, 3, 19, 20, 900].map(at),
            [None, Some(10), Some(10), Some(11), Some(11)]
        );
    }

    #[test]
    fn a_place_written_in_the_text_counts_as_a_rare_word() {
        let mut nothing = |places: &[&Place]| vec![String::new(); places.len()];
        let places: Vec<Record> = (0..60)
            .map(|i| proxy(&format!("src/{i}.rs"), &name(i), "The cart of the shop."))
            .collect();
        let asked = || weighed("the cart is empty");
        let written = HashMap::from([(40, rarity(60.0, 1.0))]);
        let ranked = rank_all(&places, asked(), &written, Some(&mut nothing));
        assert_eq!(names(&ranked.by_words)[0], name(40));
        assert!(ranked.is_clear(), "{ranked:?}");
        assert_eq!(ranked.by_words.hits[0].why.as_deref(), Some(WHY_NAMED));
        assert_eq!(ranked.by_words.hits[1].why.as_deref(), Some(WHY_WORDS));
        let ranked = rank_all(&places, asked(), &HashMap::new(), Some(&mut nothing));
        assert!(!ranked.is_clear(), "{ranked:?}");
        // A text of nothing but the name finds it as well.
        let places = vec![proxy("src/a.rs", "load", ""), proxy("src/b.rs", "save", "")];
        let written = HashMap::from([(1, rarity(2.0, 1.0))]);
        let ranked = rank_all(&places, Vec::new(), &written, Some(&mut nothing));
        assert_eq!(names(&ranked.by_words), ["save"]);
        assert!(ranked.is_clear() && ranked.worth.is_finite(), "{ranked:?}");
    }

    #[test]
    fn a_function_comes_before_the_type_with_its_words() {
        let places = vec![
            proxy("src/a.rs", "Refund::Order", "struct Order"),
            proxy("src/b.rs", "Refund::order", "fn order"),
        ];
        let hits = found(places, "how does the refund of an order work?");
        assert_eq!(names(&hits), ["Refund::order", "Refund::Order"]);
        // The heading of a document isn't a type.
        let mut heading = proxy("a/refund.md", "Refund an order", "");
        heading.data["kind"] = json!("section");
        let places = vec![heading, proxy("b/refund.rs", "refund_an_order", "")];
        let hits = found(places, "which doc explains how to refund an order?");
        assert_eq!(names(&hits), ["Refund an order", "refund_an_order"]);
    }

    #[test]
    fn a_long_function_comes_before_a_short_one_with_its_words() {
        let place = |path: &str| proxy(path, "refund_order", "fn refund_order(id: u64)");
        let code = |lines: usize| "let total = amount + shipping;\n".repeat(lines);
        let first = |lines_of_a: usize, lines_of_b: usize| {
            let mut read = |places: &[&Place]| {
                let of = |place: &&Place| match place.path {
                    "src/a.rs" => code(lines_of_a),
                    _ => code(lines_of_b),
                };
                places.iter().map(of).collect()
            };
            let places = vec![place("src/a.rs"), place("src/b.rs")];
            let hits = ranked(places, "refund an order", &mut read).by_words.hits;
            hits[0].path.clone().unwrap()
        };
        assert_eq!(first(30, 1), "src/a.rs");
        assert_eq!(first(1, 30), "src/b.rs");
        // One whose code can't be read is neither.
        assert_eq!(first(1, 0), "src/b.rs");
        assert_eq!(first(0, 30), "src/b.rs");
    }

    #[test]
    fn a_place_gains_from_another_that_fits_in_its_file() {
        let mut whole_file = proxy("src/alone.rs", "whole file", "");
        whole_file.data["kind"] = json!("file");
        let proxies = [
            proxy("src/alone.rs", "a", ""),
            whole_file,
            proxy("src/cart.rs", "b", ""),
            proxy("src/cart.rs", "c", ""),
            proxy("src/cart.rs", "f", ""),
            proxy("src/twins.rs", "d", ""),
            proxy("src/twins.rs", "e", ""),
        ];
        let words = WordTable::of(&proxies);
        let places = words.places(|_| true);
        let scores = [10.0, 1.0, 9.0, 8.0, 2.0, 4.0, 4.0];
        let candidate = |(score, place)| {
            let candidate = Candidate {
                place,
                counts: Vec::new(),
                lengths: [0; 4],
                written: 0.0,
            };
            (score, candidate)
        };
        let scored = scores.into_iter().zip(places.all()).map(candidate);
        let mut scored: Vec<(f32, Candidate)> = scored.collect();
        scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        add_company(&mut scored);
        let of = |(score, c): &(f32, Candidate)| (c.place.symbol.to_string(), *score);
        let scores: Vec<(String, f32)> = scored.iter().map(of).collect();
        let expected = [
            ("b", 9.0 + COMPANY * 8.0),
            ("a", 10.0),
            ("c", 8.0 + COMPANY * 9.0),
            ("d", 4.0 + COMPANY * 4.0),
            ("e", 4.0 + COMPANY * 4.0),
            ("f", 2.0 + COMPANY * 9.0),
            ("whole file", 1.0),
        ];
        assert_eq!(
            scores,
            expected.map(|(name, score)| (name.to_string(), score))
        );
    }

    #[test]
    fn what_a_form_adds_to_a_report_is_left_out() {
        let title = "Fix <!-- axil --> and https://shop.example/cart";
        assert_eq!(without_form(title), title);
        let report = "Cart is empty\n\
            <!-- Describe it.\nUse `code` marks. --> <!-- And how? -->It fails.\r\n\
            - [x] I searched for similar reports\n\
            - [ ] repair the price\n\
            See <https://shop.example/cart?id=1#top>, http://a.example/b and\n\
            {http://a.example/b} git+https://a.example file://cart.txt\n\
            \t<!-- open\n<!-- as well\n";
        let left = "Cart is empty\n\
            It fails.\r\n\
            - [ ] repair the price\n\
            See <>,  and\n\
            {} git+https://a.example file://cart.txt\n\
            \t<!-- open\n<!-- as well";
        assert_eq!(without_form(report), left);
        assert!(is_ticked("\t* [X] I read the guide") && !is_ticked("[x] of a table"));
        // Nothing but the start of an address, and letters of more than one byte.
        assert_eq!(without_form("a\nhttps://\nhttps://é/blob/x"), "a\n\n");
        assert_eq!(without_form("a\n–http://é ü://http\n"), "a\n– ü://http");
        assert_eq!(without_form("\n"), "");
    }

    #[test]
    fn code_in_a_report_stays_as_it_is() {
        for code in [
            "`<div><!--` hangs in `skip_comment`, and --> too",
            "```rust\nif text.starts_with(\"<!--\") {\n  skip_comment(text, \"-->\");\n}\n```",
            "await fetch(\"http://localhost:8080/api/refund_order\");",
            "curl 'http://localhost:8080/api/refund_order'",
        ] {
            let report = format!("The lexer skips too much\n{code}\n<!-- Steps -->");
            let left = format!("The lexer skips too much\n{code}");
            assert_eq!(without_form(&report), left);
        }
    }

    #[test]
    fn an_address_of_code_keeps_its_file_and_line() {
        let repository = "https://git.example/o/r/blob/0a1b/src/price.rs";
        for (address, left) in [
            (repository.to_string(), "src/price.rs"),
            (format!("{repository}?plain=1"), "src/price.rs"),
            (format!("{repository}#L12-L14"), "src/price.rs:12"),
            (format!("{repository}?ref_type=heads#L6"), "src/price.rs:6"),
            (format!("{repository}#how_to_start"), "src/price.rs"),
            (
                "https://example.org/blob/main/src/price.rs".into(),
                "src/price.rs",
            ),
            (
                "https://git.example/o/r/blame/a/price.rs#L5".into(),
                "o/r/blame/a/price.rs:5",
            ),
            (
                "http://localhost:5173/src/price.rs?t=1767:12:5".into(),
                "src/price.rs:12",
            ),
            (
                "http://localhost:5173/src/price.rs:9".into(),
                "src/price.rs:9",
            ),
            (
                "http://localhost:5173/@fs/D:/shop/price.ts:9:1".into(),
                "/shop/price.ts:9",
            ),
            ("http://localhost:5173/cart".into(), ""),
            ("https://example.org/?q=/blob/main/src/price.rs".into(), ""),
            ("https://example.org/proxy?to=db.internal:5432".into(), ""),
        ] {
            let line = |address: &str| format!("  at total ({address}) in");
            assert_eq!(without_addresses(&line(&address)), line(left), "{address}");
            let question = |address: &str| format!("Is it {address}?");
            let asked = without_addresses(&question(&address));
            assert_eq!(asked, question(left), "{address}");
        }
    }

    #[test]
    fn a_long_text_of_marks_is_read_in_one_go() {
        let started = std::time::Instant::now();
        for mark in [
            "<!--",
            "<!--\n",
            "\n",
            "http://",
            "http://x/a.a?",
            "a.a?",
            "- [x]\n",
        ] {
            let text = format!("title\n{}", mark.repeat(100_000));
            lines_in(&without_form(&text));
        }
        // Each takes some milliseconds. If the time grew with the square, minutes.
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    #[test]
    fn files_about_the_work_are_told_from_documentation() {
        let work = ["CONTRIBUTING.md", "packages/a/CHANGELOG.md", "History.md"];
        assert!(work.iter().all(|path| is_about_the_work(path)));
        let others = ["docs/history.md", "src/changelog.rs", "README.md", "a.md"];
        assert!(!others.iter().any(|path| is_about_the_work(path)));
    }

    #[test]
    fn tests_and_docs_come_later_unless_asked_for() {
        let proxies = || {
            vec![
                proxy(
                    "tests/refund.rs",
                    "refund_of_an_order",
                    "fn refund_of_an_order()",
                ),
                proxy(
                    "docs/refund.md",
                    "Refund an order",
                    "How to refund an order.",
                ),
                proxy(
                    "src/orders.rs",
                    "refund_order",
                    "fn refund_order(id: u64, by: Clerk, at: Time)",
                ),
            ]
        };
        assert_eq!(
            names(&found(proxies(), "how is an order refunded?"))[0],
            "refund_order"
        );
        let asked = found(proxies(), "which test covers the refund of an order?");
        assert_eq!(names(&asked)[0], "refund_of_an_order");
    }

    #[test]
    fn what_only_shows_a_thing_comes_after_what_does_it() {
        let first = |other: &str, question: &str| {
            let of = |path: &str| proxy(path, "refund_order", "fn refund_order(id: u64)");
            let hits = found(vec![of(other), of("src/orders.ts")], question).hits;
            hits[0].path.clone().unwrap()
        };
        let question = "how is an order refunded?";
        for other in [
            "examples/orders.ts",
            "packages/shop/playground/orders.ts",
            "e2e/orders.ts",
            "src/__mocks__/orders.ts",
            "benchmarks/orders.ts",
            "config/orders.json",
            "config/orders.yaml",
            "types/orders.d.ts",
            "types/orders.d.cts",
        ] {
            assert_eq!(first(other, question), "src/orders.ts", "{other}");
        }
        // By its place alone, the other would come first: as many words, earlier letters.
        for other in ["docs/orders.ts", "scripts/orders.ts", "tools/orders.ts"] {
            let of = |path: &str| proxy(path, "refund_order", "fn refund_order(id: u64)");
            let hits = found(vec![of(other), of("web/orders.ts")], question).hits;
            assert_eq!(hits[0].path.as_deref(), Some("web/orders.ts"), "{other}");
        }
        // A folder's name, not a part of one or of the file.
        for other in ["lib/demography/orders.ts", "lib/example.ts"] {
            assert!(!is_test(other), "{other}");
        }
        for other in ["src/scripting/orders.ts", "src/tools.ts"] {
            assert!(!is_beside_the_program(other), "{other}");
        }
        let asked = "why is the benchmark that refunds an order slow?";
        assert_eq!(first("benchmarks/orders.ts", asked), "benchmarks/orders.ts");
    }

    #[test]
    fn a_word_met_by_chance_is_not_clear() {
        let proxies = vec![
            proxy("src/branch.rs", "Branch::merge", "fn merge(&self)"),
            proxy("src/list.rs", "clean", "fn clean()"),
        ];
        assert!(!found(proxies, "clean up my old local notes and photos").is_clear());
        assert!(!found(Vec::new(), "how is an order refunded?").is_clear());
    }

    #[test]
    fn a_short_question_needs_nearly_all_its_words() {
        let hits = |asked, coverage| WordHits {
            asked,
            matched: 2,
            coverage,
            in_name: true,
            ..Default::default()
        };
        assert!(hits(4, 0.6).is_clear() && !hits(3, 0.6).is_clear());
        assert!(hits(2, 1.0).is_clear() && !hits(6, 0.4).is_clear());
        // Not by its place in the signature or the comment alone.
        let mut elsewhere = hits(4, 1.0);
        elsewhere.in_name = false;
        elsewhere.matched = 4;
        assert!(!elsewhere.is_clear());
    }

    #[test]
    fn a_name_in_the_prompt_is_found_by_itself() {
        assert_eq!(
            names_in("does `Cart::add_item` call apply_discount(), or main.rs? Please check."),
            ["Cart::add_item", "apply_discount"]
        );
        let mut proxies = vec![
            proxy("src/cart.rs", "Cart::add_item", ""),
            proxy("tests/cart.rs", "add_item", ""),
        ];
        let names = ["add_item"];
        assert_eq!(named(&proxies, &names), ["src/cart.rs"]);
        // Many of one name: none is the one meant.
        proxies.extend((0..3).map(|i| proxy(&format!("src/{i}.rs"), "add_item", "")));
        assert!(named(&proxies, &names).is_empty());
        assert_eq!(named(&proxies, &["Cart::add_item"]).len(), 1);
        // What stands before a plain word must be here too, a variable needn't.
        proxies.push(proxy("src/text.rs", "join", ""));
        proxies.push(proxy("src/text.rs", "full_name", ""));
        assert!(named(&proxies, &["Path::join"]).is_empty());
        assert_eq!(named(&proxies, &["text::join"]).len(), 1);
        assert_eq!(named(&proxies, &["user.full_name"]).len(), 1);
        // A test is shown if nothing else has its name.
        proxies.push(proxy("tests/cart.rs", "test_add_item", ""));
        assert_eq!(named(&proxies, &["test_add_item"]).len(), 1);
    }

    #[test]
    fn a_question_in_another_script_can_name_the_words() {
        let proxies = || {
            vec![
                proxy(
                    "src/session.rs",
                    "SessionCookieStore::save",
                    "fn save(&self)",
                ),
                proxy("src/cart.rs", "Cart::total", "fn total(&self) -> Money"),
            ]
        };
        for question in ["session cookie ถูกเก็บไว้ที่ไหน", "где хранится session cookie?"]
        {
            let hits = found(proxies(), question);
            assert_eq!(names(&hits)[0], "SessionCookieStore::save");
            assert!(hits.is_clear(), "{question}: {hits:?}");
        }
        assert!(!found(proxies(), "спасибо, всё хорошо").is_clear());
    }

    #[test]
    fn equal_hits_keep_one_order() {
        let proxies = || {
            let mut all = vec![
                proxy("src/b.rs", "load_order", ""),
                proxy("src/a.rs", "load_order", ""),
            ];
            all.reverse();
            all
        };
        let places = |hits: WordHits| hits.hits.into_iter().map(|h| h.path).collect::<Vec<_>>();
        let mut other = proxies();
        other.reverse();
        assert_eq!(
            places(found(proxies(), "load order")),
            places(found(other, "load order"))
        );
    }
}
