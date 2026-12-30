//! Finds code by the words of a question: a BM25 ranking over what the index
//! keeps of every function, type and file. It needs no embedding model, so it
//! also answers where there is no time to load one, such as at a prompt.
//!
//! The full-text engine can't rank these. To it `SessionCookieStore` is one
//! word, which a question about a "session cookie" doesn't hold, and "saved"
//! isn't "save".

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use super::recall::{
    dedupe_proxy_pointers, last_name_part, lone_name, record_to_recall_result, RecallResult,
    NAME_SEPARATORS,
};
use super::{ProxyKind, TABLE_CODE_PROXIES};
use crate::{Axil, IndexConfig, Record};

/// Where a word can stand, each with its weight: a word of the name says more
/// than one of the signature or the comment. The index has the first three. The
/// code itself is read for the best hits only.
const FIELD_WEIGHTS: [f32; 4] = [2.0, 0.5, 1.0, 0.4];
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
const B: f32 = 0.6;

/// A test, a page of documentation and a whole file say where to read about
/// something. The question is mostly where it is done.
const TEST_WEIGHT: f32 = 0.5;
const DOCS_WEIGHT: f32 = 0.5;
const WHOLE_FILE_WEIGHT: f32 = 0.7;

/// A text of more words than this tells a story, or a log is pasted in it. It
/// isn't searched for as a whole: see [`words_to_ask`].
const MAX_WORDS: usize = 32;
/// If a long text has no question, what is wanted mostly comes last: as many of
/// its last sentences as have this many words.
const ENOUGH_WORDS: usize = 4;

/// In an index with fewer entries, a word that most of them have can still be
/// what the question is about.
const SMALL_PROJECT: f32 = 20.0;

/// With more proxies than this, reading them all takes longer than a prompt
/// can wait (11,000 took about a quarter of a second on a desktop PC).
const MAX_PROXIES: usize = 40_000;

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
/// Reads every proxy, so its time grows with the project. Of a very large one
/// it finds nothing.
pub fn search_by_words(db: &Axil, question: &str, top_k: usize) -> crate::Result<WordHits> {
    let nothing_to_ask = top_k == 0 || question_words(question).is_empty();
    if nothing_to_ask || db.count(TABLE_CODE_PROXIES)? > MAX_PROXIES {
        return Ok(WordHits::default());
    }
    let proxies = db.list(TABLE_CODE_PROXIES)?;
    Ok(rank(proxies, question, top_k, None).by_words)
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

/// What reads the code of places, in their order. Empty where it can't.
type ReadCode<'a> = &'a mut dyn FnMut(&[&Record]) -> Vec<String>;

/// Code to show beside a user's prompt, or nothing when the prompt isn't
/// clearly about a place in the code: a wrong pointer costs a wrong read.
///
/// A name written in the prompt (`parse_config`, `URLResolver`) comes first,
/// whatever else the prompt says.
///
/// This knows only what the index has. [`hints_with_files`] finds more.
pub fn hints_for_prompt(db: &Axil, prompt: &str, top_k: usize) -> crate::Result<Vec<Hint>> {
    hints(db, None, prompt, top_k)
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
    hints(db, Some((root, config)), prompt, top_k)
}

fn hints(
    db: &Axil,
    project: Option<(&Path, &IndexConfig)>,
    prompt: &str,
    top_k: usize,
) -> crate::Result<Vec<Hint>> {
    let no_question = names_in(prompt).is_empty() && question_words(prompt).len() < 2;
    if top_k == 0 || no_question || db.count(TABLE_CODE_PROXIES)? > MAX_PROXIES {
        return Ok(Vec::new());
    }
    let proxies = db.list(TABLE_CODE_PROXIES)?;
    let prompt = without_project(prompt, &proxies);
    let mut named = named(&proxies, &names_in(&prompt));
    // `rank` takes the proxies, and the hits are known only after it.
    let mut starts: HashMap<String, Vec<usize>> = HashMap::new();
    for proxy in proxies.iter().filter(|proxy| is_symbol(proxy)) {
        let line = proxy.data.get("line_start").and_then(Value::as_u64);
        let of_file = starts
            .entry(text_of(proxy, "path").to_string())
            .or_default();
        of_file.extend(line.and_then(|line| usize::try_from(line).ok()));
    }
    let next_after = |path: &str, line: Option<usize>| {
        let lines = starts.get(path)?.iter();
        lines.filter(|next| Some(**next) > line).min().copied()
    };
    let mut unchanged = HashSet::new();
    let most = top_k.max(LOOK_INTO);
    let ranked = match project {
        None => rank(proxies, &prompt, most, None),
        Some((root, config)) => {
            let mut read = |places: &[&Record]| {
                let code = places.iter().filter(|place| is_symbol(place));
                let ranked = code.map(|place| text_of(place, "path"));
                let named = named.iter().flatten().filter_map(|hit| hit.path.as_deref());
                let paths = ranked.chain(named).map(str::to_string).collect();
                unchanged = super::freshness::unchanged_among(db, root, config, &paths);
                read_code(root, places, &unchanged, next_after)
            };
            rank(proxies, &prompt, most, Some(&mut read))
        }
    };
    let clear = ranked.is_clear();
    let by_words = ranked.by_words.hits;
    // Where several places have a written name, the rest of the prompt says
    // which is meant. The others come after what its words find.
    let mut hits = Vec::new();
    let mut others = Vec::new();
    for places in &mut named {
        places.sort_by_key(|hit| {
            let same =
                |other: &RecallResult| (&other.path, &other.symbol) == (&hit.path, &hit.symbol);
            by_words.iter().position(same).unwrap_or(usize::MAX)
        });
        let mut places = places.drain(..);
        hits.extend(places.next());
        others.extend(places);
    }
    if clear {
        hits.extend(by_words.into_iter().take(top_k));
    }
    hits.extend(others);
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
    Ok(hits.into_iter().map(hint).collect())
}

fn is_symbol(proxy: &Record) -> bool {
    text_of(proxy, "kind") == ProxyKind::Symbol.as_str()
}

/// The code of `places`, each up to the next function or type at the latest.
/// Only of files in `unchanged`: elsewhere those lines are of something else by
/// now.
fn read_code(
    root: &Path,
    places: &[&Record],
    unchanged: &HashSet<String>,
    next_after: impl Fn(&str, Option<usize>) -> Option<usize>,
) -> Vec<String> {
    let mut of_file: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, place) in places.iter().enumerate() {
        let path = text_of(place, "path");
        if is_symbol(place) && unchanged.contains(path) {
            of_file.entry(path).or_default().push(i);
        }
    }
    let mut all = vec![String::new(); places.len()];
    for (path, of_file) in of_file {
        let source = std::fs::read_to_string(root.join(path)).unwrap_or_default();
        let lines: Vec<&str> = source.lines().collect();
        for i in of_file {
            let first = line_of(places[i]);
            let next = next_after(path, Some(first));
            let symbol = text_of(places[i], "symbol");
            if let Some(extent) = super::excerpt::extent(&lines, first, symbol, next) {
                let code = lines[first - 1..extent.last].iter();
                let code = code.filter(|line| line.len() <= LONGEST_LINE);
                all[i] = code.copied().collect::<Vec<_>>().join("\n");
            }
        }
    }
    all
}

/// The line a place begins in, or 0.
fn line_of(place: &Record) -> usize {
    let line = place.data.get("line_start").and_then(Value::as_u64);
    line.and_then(|line| usize::try_from(line).ok())
        .unwrap_or(0)
}

/// One proxy with at least one of the question's words: how often each stands
/// in each field, and how long the fields are.
struct Candidate {
    record: Record,
    counts: Vec<[u32; 4]>,
    lengths: [u32; 4],
}

impl Candidate {
    /// Whether the question's word `i` is in what the index has of it.
    fn has(&self, i: usize) -> bool {
        self.counts[i][INDEXED].iter().any(|&n| n > 0)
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
    /// Only if the code was read.
    by_code: Option<ByCode>,
}

/// What the code itself says about the best hit.
#[derive(Debug)]
struct ByCode {
    /// As in [`WordHits`], but with the words in the code.
    matched: usize,
    coverage: f32,
    /// How many times the score of the fourth place in other files it has.
    lead: f32,
}

impl Ranked {
    /// As [`WordHits::is_clear`]. With the code read, words in it count as well,
    /// and the best hit must stand out: if places all over the project fit about
    /// equally, the words don't say which is meant. Others in its own file only
    /// confirm it.
    ///
    /// The numbers are from what commit messages of Django, FastAPI and Flask
    /// say and which functions the commits changed.
    fn is_clear(&self) -> bool {
        let words = &self.by_words;
        let Some(code) = &self.by_code else {
            return words.is_clear();
        };
        let many = words.in_name && code.matched >= 4 && code.coverage >= 0.5;
        (words.is_clear() || many) && code.lead >= 1.15
    }
}

fn rank(proxies: Vec<Record>, question: &str, top_k: usize, read: Option<ReadCode>) -> Ranked {
    let words = words_to_ask(&without_project(question, &proxies));
    let total = proxies.len() as f32;
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut having = vec![0u32; words.len()];
    let mut lengths = [0u64; 4];
    for record in proxies {
        let mut counts = vec![[0u32; 4]; words.len()];
        let mut own = [0u32; 4];
        for (field, text) in fields(&record).into_iter().enumerate() {
            each_word(text, |word| {
                own[field] += 1;
                if let Some(i) = words.iter().position(|w| w == word) {
                    counts[i][field] += 1;
                }
            });
            lengths[field] += u64::from(own[field]);
        }
        let mut any = false;
        for (count, having) in counts.iter().zip(&mut having) {
            if count.iter().any(|&n| n > 0) {
                *having += 1;
                any = true;
            }
        }
        if any {
            candidates.push(Candidate {
                record,
                counts,
                lengths: own,
            });
        }
    }

    let mut average = lengths.map(|n| (n as f32 / total.max(1.0)).max(1.0));
    average[CODE] = USUAL_CODE_WORDS;
    let rarity: Vec<f32> = having
        .iter()
        .map(|&n| (1.0 + (total - n as f32 + 0.5) / (n as f32 + 0.5)).ln())
        .collect();
    let about = About::of(&words);
    let best_first = |candidates: Vec<Candidate>| {
        let mut scored: Vec<(f32, Candidate)> = candidates
            .into_iter()
            .map(|c| (bm25(&c, &rarity, &average) * about.weight_of(&c.record), c))
            .collect();
        // Equal scores by place, so that a new index gives the same answer.
        scored.sort_by(|(a, x), (b, y)| {
            let (x, y) = (&x.record, &y.record);
            let by_place = || place(x).cmp(&place(y)).then(line_of(x).cmp(&line_of(y)));
            b.total_cmp(a).then_with(by_place)
        });
        scored
    };
    let mut scored = best_first(candidates);
    let mut others = Vec::new();
    let code_is_read = read.is_some();
    if let Some(read) = read {
        // One symbol can have two proxies, and two symbols of a file one name.
        let mut seen = HashSet::new();
        scored.retain(|(_, c)| {
            let (path, symbol) = place(&c.record);
            seen.insert((path.to_string(), symbol.to_string(), line_of(&c.record)))
        });
        others = scored.split_off(scored.len().min(LOOK_INTO));
        let mut first: Vec<Candidate> = scored.into_iter().map(|(_, c)| c).collect();
        let code = read(&first.iter().map(|c| &c.record).collect::<Vec<_>>());
        for (candidate, code) in first.iter_mut().zip(&code) {
            candidate.count_code(code, &words);
        }
        scored = best_first(first);
    }

    let Some((best_score, best)) = scored.first() else {
        return Ranked::default();
    };
    // A word that is nowhere in the project says that the question is about
    // something else, but not if it is of another script than the code: then
    // only the question's language differs. A word that most of the project
    // has, such as its name in every path, fits any place in it.
    let counted = |&i: &usize| match having[i] {
        0 => words[i].is_ascii(),
        n => n as f32 <= total / 2.0 || total < SMALL_PROJECT,
    };
    let asked: Vec<usize> = (0..words.len()).filter(counted).collect();
    let all: f32 = asked.iter().map(|&i| rarity[i]).sum();
    let part = |has: &dyn Fn(usize) -> bool| {
        let found: Vec<usize> = asked.iter().copied().filter(|&i| has(i)).collect();
        let rarity: f32 = found.iter().map(|&i| rarity[i]).sum();
        (found.len(), rarity / all.max(f32::MIN_POSITIVE))
    };
    let (matched, coverage) = part(&|i| best.has(i));
    let by_code = code_is_read.then(|| {
        let (matched, coverage) = part(&|i| best.has(i) || best.counts[i][CODE] > 0);
        let own = text_of(&best.record, "path");
        let elsewhere = |(_, c): &&(f32, Candidate)| text_of(&c.record, "path") != own;
        // One large file can have all the places whose code was read.
        let mut elsewhere = scored.iter().chain(&others).filter(elsewhere);
        let fourth = elsewhere.nth(3).map_or(0.0, |(score, _)| *score);
        ByCode {
            matched,
            coverage,
            lead: best_score / fourth.max(f32::MIN_POSITIVE),
        }
    });
    let in_name = asked.iter().any(|&i| best.counts[i][NAME] > 0);
    let own_name = question_words(last_name_part(text_of(&best.record, "symbol")));
    let whole_name = own_name.len() > 1 && own_name.iter().all(|word| words.contains(word));
    // A few more than asked for: one symbol can have two proxies.
    let hits = scored
        .iter()
        .take(top_k.saturating_mul(3))
        .filter_map(|(score, c)| pointer(&c.record, *score, WHY_WORDS))
        .collect();
    Ranked {
        by_words: WordHits {
            hits: dedupe_proxy_pointers(hits, top_k),
            asked: asked.len(),
            matched,
            coverage,
            in_name,
            whole_name,
        },
        by_code,
    }
}

/// `question` without the project's name where it stands as a name (`FastAPI`).
/// All of the code here belongs to that project, so the name points nowhere.
/// A name that is a plain word stays: in a project `cart` it can be the cart.
fn without_project(question: &str, proxies: &[Record]) -> String {
    // Every proxy begins with "project > path".
    let first = proxies.first().map_or("", |r| text_of(r, "proxy_text"));
    let project = first.split_once(" > ").map_or("", |(project, _)| project);
    let is_project = |token: &&str| {
        let token = token.trim_matches(NAME_SEPARATORS);
        token.eq_ignore_ascii_case(project) && lone_name(token).is_some()
    };
    let kept = question.split_inclusive(|c| !of_a_name(c));
    kept.filter(|token| !is_project(&token.trim_end_matches(|c| !of_a_name(c))))
        .collect()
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

fn bm25(candidate: &Candidate, rarity: &[f32], average: &[f32; 4]) -> f32 {
    let of_word = |(count, rarity): (&[u32; 4], &f32)| {
        let mut weighted = 0.0;
        for field in [NAME, PATH, TEXT, CODE] {
            let length = candidate.lengths[field] as f32 / average[field];
            weighted += FIELD_WEIGHTS[field] * count[field] as f32 / (1.0 - B + B * length);
        }
        rarity * weighted / (K1 + weighted)
    };
    candidate.counts.iter().zip(rarity).map(of_word).sum()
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
        Self {
            tests: about("test"),
            docs: about("doc") || about("readm") || about("guid"),
        }
    }

    fn weight_of(&self, record: &Record) -> f32 {
        let path = text_of(record, "path");
        let mut weight = 1.0;
        if !self.tests && is_test(path) {
            weight *= TEST_WEIGHT;
        }
        if !self.docs && is_docs(path) {
            weight *= DOCS_WEIGHT;
        }
        if text_of(record, "symbol").is_empty() {
            weight *= WHOLE_FILE_WEIGHT;
        }
        weight
    }
}

fn is_test(path: &str) -> bool {
    let path = path.to_lowercase();
    let mut parts = path.split(['/', '\\']);
    let file = parts.next_back().unwrap_or("");
    let stem = file.split('.').next().unwrap_or("");
    parts.any(|dir| {
        matches!(
            dir,
            "test" | "tests" | "__tests__" | "spec" | "testdata" | "fixtures" | "benches"
        )
    }) || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || file.contains(".test.")
        || file.contains(".spec.")
}

fn is_docs(path: &str) -> bool {
    let ending = path.rsplit('.').next().unwrap_or("");
    ["md", "mdx", "rst", "txt"]
        .iter()
        .any(|docs| ending.eq_ignore_ascii_case(docs))
}

/// The proxies that have one of `names`, for each name those of the type or
/// module that stands before it, if there are any. A name that many things have
/// says nothing about which is meant.
fn named(proxies: &[Record], names: &[&str]) -> Vec<Vec<RecallResult>> {
    const MOST_OF_ONE_NAME: usize = 3;
    let mut hits = Vec::new();
    for written in names {
        let name = last_name_part(written);
        let owner = &written[..written.len() - name.len()];
        let owner = last_name_part(owner.trim_end_matches(NAME_SEPARATORS));
        // `os.path.join` is not the `join` of this project. But before a name
        // that isn't a plain word there may be a variable: `user.full_name`.
        let must_be_of = !owner.is_empty() && lone_name(name).is_none();
        let of = |r: &Record| {
            let path = text_of(r, "path").split(['/', '\\', '.']);
            let mut parts = text_of(r, "symbol").split(NAME_SEPARATORS).chain(path);
            !owner.is_empty() && parts.any(|part| part.eq_ignore_ascii_case(owner))
        };
        let mut seen = HashSet::new();
        let mut found: Vec<&Record> = proxies
            .iter()
            .filter(|r| last_name_part(text_of(r, "symbol")).eq_ignore_ascii_case(name))
            .filter(|r| seen.insert(place(r)))
            .collect();
        let no_test = |r: &Record| !is_test(text_of(r, "path"));
        if must_be_of && !found.iter().any(|r| of(r)) {
            continue;
        }
        for better in [&of as &dyn Fn(&Record) -> bool, &no_test] {
            if found.iter().any(|r| better(r)) {
                found.retain(|r| better(r));
            }
        }
        if found.len() <= MOST_OF_ONE_NAME {
            let found = found.iter().filter_map(|r| pointer(r, 1.0, WHY_NAMED));
            hits.push(found.collect());
        }
    }
    hits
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

fn text_of<'a>(record: &'a Record, key: &str) -> &'a str {
    record.data.get(key).and_then(Value::as_str).unwrap_or("")
}

fn place(record: &Record) -> (&str, &str) {
    (text_of(record, "path"), text_of(record, "symbol"))
}

/// Name, path, and signature with comment. A file goes by its own name.
fn fields(record: &Record) -> [&str; 3] {
    let path = text_of(record, "path");
    let name = match text_of(record, "symbol") {
        "" => path.rsplit(['/', '\\']).next().unwrap_or(path),
        symbol => symbol,
    };
    // The first line repeats the path and the name.
    let text = text_of(record, "proxy_text");
    let text = text.split_once('\n').map_or("", |(_, rest)| rest);
    [name, path, text]
}

/// The words to search for: those of the questions in the text if it has any.
/// What stands beside them ("Answer in two sentences. Name each file.") says
/// how to answer, and a story before them has words of everything.
///
/// Of a long text without a question only the last sentences.
fn words_to_ask(text: &str) -> Vec<String> {
    let is_question = |sentence: &&str| sentence.ends_with(['?', '？', '؟']);
    let questions: Vec<&str> = sentences(text).into_iter().filter(is_question).collect();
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
/// lowercase, and without the endings of [`reduce`].
fn each_word(text: &str, mut use_word: impl FnMut(&str)) {
    each_plain_word(text, |word| {
        reduce(word);
        use_word(word);
    });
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
        rank(proxies, question, 5, None).by_words
    }

    fn named(proxies: &[Record], names: &[&str]) -> Vec<RecallResult> {
        super::named(proxies, names).concat()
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
            let mut read = |places: &[&Record]| -> Vec<String> {
                asked_for = places.iter().map(|r| place(r).1.to_string()).collect();
                let of = |r: &&Record| match place(r).1 {
                    "check_order" => code.to_string(),
                    _ => String::new(),
                };
                places.iter().map(of).collect()
            };
            let ranked = rank(places(), question, 5, Some(&mut read));
            assert_eq!(asked_for, ["order_hash_value", "check_order"]);
            ranked
        };
        let ranked = with_code("if payment.done { hash = renew(hash) }");
        assert_eq!(names(&ranked.by_words)[0], "check_order");
        // What the index has of it stays apart from what its code has.
        let code = ranked.by_code.as_ref().unwrap();
        assert_eq!((ranked.by_words.matched, code.matched), (2, 4));
        assert!(ranked.is_clear(), "{ranked:?}");
        let ranked = with_code("");
        assert_eq!(names(&ranked.by_words)[0], "order_hash_value");
    }

    #[test]
    fn with_the_code_read_the_best_hit_must_stand_out() {
        let ranked = |matched, coverage, code_coverage, lead| Ranked {
            by_words: WordHits {
                asked: 6,
                matched,
                coverage,
                in_name: true,
                ..Default::default()
            },
            by_code: Some(ByCode {
                matched: 4,
                coverage: code_coverage,
                lead,
            }),
        };
        assert!(ranked(3, 0.6, 0.6, 1.2).is_clear());
        assert!(!ranked(3, 0.6, 0.6, 1.1).is_clear());
        // Too few of the words are in the index, but its code has the others.
        assert!(ranked(1, 0.3, 0.6, 1.2).is_clear());
        assert!(!ranked(1, 0.3, 0.6, 1.1).is_clear());
        assert!(!ranked(1, 0.3, 0.4, 1.2).is_clear());
        let mut elsewhere = ranked(1, 0.3, 0.6, 1.2);
        elsewhere.by_words.in_name = false;
        assert!(!elsewhere.is_clear());
        // The same in five files: none of them is the one meant. In one file
        // they are all about it.
        let clear = |same: &dyn Fn(usize) -> Record, many: usize| {
            let mut nothing = |places: &[&Record]| vec![String::new(); places.len()];
            let places = shop((0..many).map(same).collect());
            rank(places, "load the order", 5, Some(&mut nothing)).is_clear()
        };
        let files = |i| proxy(&format!("src/{i}.rs"), "load_order", "");
        assert!(clear(&files, 4) && !clear(&files, 5));
        let types = ["Shop", "Mail", "Post", "Page", "Json"];
        let types = |i: usize| proxy("src/load.rs", &format!("{}::load_order", types[i]), "");
        assert!(clear(&types, 5));
    }

    #[test]
    fn a_file_that_has_all_the_best_places_isnt_enough_to_stand_out() {
        let nothing = |places: &[&Record]| vec![String::new(); places.len()];
        let clear = |elsewhere: usize| {
            let mut read = nothing;
            let load = |i: usize| proxy("src/load.rs", &format!("{}::load_order", name(i)), "");
            let other = |i: usize| proxy(&format!("src/{i}.rs"), "load_order", "");
            let mut places: Vec<Record> = (0..LOOK_INTO + 5).map(load).collect();
            places.extend((0..elsewhere).map(other));
            // Enough others that the words aren't in most of the project.
            places.extend((0..80).map(|i| proxy("src/x.rs", &name(i), "")));
            // The one with a comment about it is the best.
            places.push(proxy("src/load.rs", "load_order", "Load the order."));
            rank(places, "load the order", 5, Some(&mut read)).is_clear()
        };
        assert!(clear(3) && !clear(4));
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
        let mut read = |places: &[&Record]| -> Vec<String> {
            let of = |r: &&Record| match line_of(r) {
                20 => "fn save(&self) { sync_log(); }".to_string(),
                _ => String::new(),
            };
            places.iter().map(of).collect()
        };
        let places = shop(vec![method(3), method(20)]);
        let ranked = rank(places, "how does save sync the log?", 5, Some(&mut read));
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
        let places: Vec<&Record> = places.iter().collect();
        let code = read_code(dir.path(), &places, &unchanged, next);
        assert_eq!(code[0], "def two():\n    more()");
        assert_eq!(code[1], "def one():\n    first()\n    last()");
        assert!(code[2..].iter().all(String::is_empty), "{:?}", &code[2..]);
    }

    #[test]
    fn the_name_of_the_project_points_nowhere() {
        let proxies = |project: &str| -> Vec<Record> {
            let named = |mut r: Record| {
                let text = text_of(&r, "proxy_text").replacen("shop", project, 1);
                r.data["proxy_text"] = json!(text);
                r
            };
            let own = proxy("src/app.rs", "WebShop", "The web shop itself.");
            shop(vec![own]).into_iter().map(named).collect()
        };
        let asked = "In WebShop, who may do that? WebShop::total or `WebShop`.";
        assert_eq!(
            without_project(asked, &proxies("webshop")),
            "In  who may do that? WebShop::total or `."
        );
        assert_eq!(without_project(asked, &proxies("other")), asked);
        assert_eq!(without_project("the cart", &proxies("cart")), "the cart");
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
        let hits = named(&proxies, &names);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path.as_deref(), Some("src/cart.rs"));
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
