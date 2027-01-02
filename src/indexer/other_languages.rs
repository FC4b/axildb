//! Questions in other languages than the one that names in code are made of.
//!
//! "下拉菜单" is in no name, but `Dropdown` is. So the words of such a question are
//! changed into the English ones that can stand for them in code. Often there are
//! several ("select", "choice", "pick"), and then it is the one that the most files
//! of the project have.
//!
//! The lists in `languages/` have what developers say for the words that occur most in
//! the names of 63 public projects, about 3,500 of them. A language model wrote them,
//! and they are all that is needed here: no model runs for a question.

use std::collections::{HashMap, HashSet};

use rust_stemmers::{Algorithm, Stemmer};

use super::word_search::as_in_index;

/// Of the English words for one of a question, only so many are looked at. The
/// lists have the words first that are usual in code.
const MOST_NAMES: usize = 6;

/// The words that one such as "Anmeldeseite" is made of have at least so many letters.
const SHORTEST_IN_COMPOUND: usize = 4;

/// What is longer isn't a word that somebody wrote.
const LONGEST_COMPOUND: usize = 40;

/// Of what has more bytes no stem is made. That would take the square of its length.
const LONGEST_STEMMED: usize = 2 * LONGEST_COMPOUND;

/// A phrase such as "inicio de sesión" has at most so many words.
const LONGEST_PHRASE: usize = 4;

/// A text that has more bytes is in another language only if its small words tell so.
/// In a shorter one, a title or a short prompt, the other words count too.
const SHORT_TEXT: usize = 400;

/// A question that has words of another language.
pub(super) struct Question<'t> {
    parts: Vec<Part<'t>>,
}

enum Part<'t> {
    /// Code, an English word, a number or what stands between words.
    AsIs(&'t str),
    /// A word that no list has. It can be a name.
    Unknown(&'t str),
    /// What a word of the question can be called in code, the most likely first.
    Known(Vec<&'static str>),
}

impl<'t> Question<'t> {
    /// The parts of `text`, or `None` if it is in English or in a language that
    /// has no list here.
    pub(super) fn of(text: &'t str) -> Option<Self> {
        let latin = Latin::of_text(text);
        let has_list = |c: char| is_cyrillic(c) || Joined::of_letter(c, false).is_some();
        if latin.is_none() && !text.chars().any(has_list) {
            return None;
        }
        let has_kana = text.chars().any(is_kana);
        let mut joined: Vec<(&Joined, Names)> = Vec::new();
        let russian = text.contains(is_cyrillic).then(|| RUSSIAN.names_for(text));
        let latin = latin.map(|latin| (&latin.words, latin.words.names_for(text)));
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            let spaced = match &russian {
                Some(names) if is_cyrillic(c) => Some((&RUSSIAN, names)),
                _ if c.is_alphabetic() => latin.as_ref().map(|(list, names)| (*list, names)),
                _ => None,
            };
            let length = if let Some(code) = code_at_start(rest) {
                parts.push(Part::AsIs(code));
                code.len()
            } else if let Some(list) = Joined::of_letter(c, has_kana) {
                let at = joined
                    .iter()
                    .position(|(other, _)| std::ptr::eq(*other, list));
                let at = at.unwrap_or_else(|| {
                    joined.push((list, list.names_for(text)));
                    joined.len() - 1
                });
                let (part, length) = Joined::first_of(&joined[at].1, rest);
                parts.push(part);
                length
            } else if let Some((list, names)) = spaced {
                list.first_of(names, rest, &mut parts)
            } else if c.is_alphanumeric() || c == '_' {
                let length = length_of_name(rest);
                parts.push(Part::AsIs(&rest[..length]));
                length
            } else {
                parts.push(Part::AsIs(&rest[..c.len_utf8()]));
                c.len_utf8()
            };
            rest = &rest[length..];
        }
        Some(Self { parts })
    }

    /// The words that [`in_english`](Self::in_english) asks for.
    pub(super) fn candidates(&self) -> Vec<&str> {
        let mut words: Vec<&str> = Vec::new();
        for part in &self.parts {
            match part {
                Part::AsIs(_) => {}
                Part::Unknown(word) => words.push(word),
                Part::Known(names) => words.extend(names),
            }
        }
        words
    }

    /// The question with English words in the place of the others. `files_with` tells
    /// how many files of the project have a word.
    ///
    /// A word that no list has stays only if the project has it: in English it would
    /// say that the question is about something else, but here it can be any word.
    pub(super) fn in_english(&self, files_with: impl Fn(&str) -> u32) -> String {
        let mut text = String::new();
        for part in &self.parts {
            let word = match part {
                Part::AsIs(as_is) => {
                    text.push_str(as_is);
                    continue;
                }
                Part::Unknown(word) => (files_with(word) > 0).then_some(*word),
                // Of equal ones the first.
                Part::Known(names) => names
                    .iter()
                    .rev()
                    .max_by_key(|name| files_with(name))
                    .copied(),
            };
            text.push(' ');
            if let Some(word) = word {
                text.push_str(word);
                text.push(' ');
            }
        }
        text
    }
}

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{30ff}') && c != '・'
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '々')
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, '\u{0400}'..='\u{04ff}') && c.is_alphabetic()
}

/// How long the name, path or number at the start of `text` is: `save_file`,
/// `src/cart.rs`, `v1.2`, `file`. The mark that ends a sentence isn't a part of it.
fn length_of_name(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let goes_on = match c {
            '.' | '/' | '\\' | ':' | '@' | '$' => {
                let next = chars.peek().map(|(_, next)| *next);
                let is_path = c == ':' && next == Some(':');
                is_path || next.is_some_and(|next| next.is_ascii_alphanumeric() || next == '_')
            }
            '_' => true,
            _ => is_mark(c) || (c.is_alphanumeric() && Joined::of_letter(c, false).is_none()),
        };
        if !goes_on {
            return at;
        }
    }
    text.len()
}

/// An accent that stands after its letter, as macOS writes them in names of files.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036f}')
}

/// What is in a list of `languages/`: English words, each with those it is in the
/// other language.
fn entries(
    list: &'static str,
) -> impl Iterator<Item = (&'static str, std::str::Split<'static, char>)> {
    list.lines().filter_map(|line| {
        let (name, words) = line.split_once(' ')?;
        Some((name, words.split(',')))
    })
}

/// English words by what they are in the other language, for the words that one text can
/// have. To get ready for the thousands of others would take longer than all the rest.
type Names = HashMap<String, Vec<&'static str>>;

/// First the names for which it is the most usual word, and then the others; both by
/// how usual they are in code. `keys_of` gives nothing for a word that isn't needed.
fn names_by_word(
    lists: &[&'static str],
    mut keys_of: impl FnMut(&'static str) -> Vec<String>,
) -> Names {
    let mut names = Names::new();
    let mut later = Vec::new();
    for (name, words) in lists.iter().flat_map(|list| entries(list)) {
        for (i, word) in words.enumerate() {
            for key in keys_of(word) {
                if i == 0 {
                    add_name(&mut names, key, name);
                } else {
                    later.push((key, name));
                }
            }
        }
    }
    for (key, name) in later {
        add_name(&mut names, key, name);
    }
    names
}

fn add_name(names: &mut Names, key: String, name: &'static str) {
    let names = names.entry(key).or_default();
    if names.len() < MOST_NAMES && !names.contains(&name) {
        names.push(name);
    }
}

/// A language that puts no spaces between its words, or puts endings at them that
/// nothing separates.
struct Joined {
    lists: &'static [&'static str],
}

/// No word of such a language that is in a list has more letters.
const LONGEST_JOINED: usize = 24;

static CHINESE: Joined = Joined {
    lists: &[
        include_str!("languages/zh.txt"),
        include_str!("languages/zh-tw.txt"),
    ],
};
static JAPANESE: Joined = Joined {
    lists: &[include_str!("languages/ja.txt")],
};
static KOREAN: Joined = Joined {
    lists: &[include_str!("languages/ko.txt")],
};
static THAI: Joined = Joined {
    lists: &[include_str!("languages/th.txt")],
};

impl Joined {
    /// The list for a word that has `c`. Chinese and Japanese share letters, but a
    /// Japanese text has others too.
    fn of_letter(c: char, has_kana: bool) -> Option<&'static Self> {
        match c {
            _ if is_kana(c) || (is_han(c) && has_kana) => Some(&JAPANESE),
            _ if is_han(c) => Some(&CHINESE),
            '\u{0e00}'..='\u{0e7f}' => Some(&THAI),
            '\u{ac00}'..='\u{d7a3}' => Some(&KOREAN),
            _ => None,
        }
    }

    /// What the lists have for words that begin with a letter of `text`.
    fn names_for(&self, text: &str) -> Names {
        let letters: HashSet<char> = text.chars().filter(|c| !c.is_ascii()).collect();
        names_by_word(self.lists, |word| {
            if !word.chars().next().is_some_and(|c| letters.contains(&c)) {
                return Vec::new();
            }
            // "サーバー" is also written "サーバ".
            let short = word.strip_suffix('ー').filter(|w| w.chars().count() > 2);
            let both = [Some(word), short].into_iter().flatten();
            both.map(String::from).collect()
        })
    }

    /// The longest word of `names` that `text` begins with, and its length. If there
    /// is none, a space for the first letter.
    fn first_of<'t>(names: &Names, text: &'t str) -> (Part<'t>, usize) {
        let ends = text.char_indices().map(|(at, c)| at + c.len_utf8());
        let ends: Vec<usize> = ends.take(LONGEST_JOINED).collect();
        let known = ends
            .iter()
            .rev()
            .find_map(|end| Some((names.get(&text[..*end])?.clone(), *end)));
        match known {
            Some((names, length)) => (Part::Known(names), length),
            None => (Part::AsIs(" "), ends.first().copied().unwrap_or(text.len())),
        }
    }
}

/// The first three letters of a word, by which it is looked up in a list. No ending
/// that changes is a part of them.
type Beginning = [char; 3];

fn beginning(word: &str) -> Option<Beginning> {
    let mut letters = word.chars();
    Some([letters.next()?, letters.next()?, letters.next()?])
}

/// A language with spaces between its words, and with endings that change.
struct Spaced {
    list: &'static str,
    algorithm: Algorithm,
    /// Words that say nothing about what is looked for.
    small: &'static [&'static [&'static str]],
    /// Whether it writes several words as one: "Anmeldeseite".
    has_compounds: bool,
}

static RUSSIAN: Spaced = Spaced {
    list: include_str!("languages/ru.txt"),
    algorithm: Algorithm::Russian,
    small: &[&[
        "а",
        "без",
        "бы",
        "был",
        "была",
        "были",
        "быть",
        "в",
        "вместо",
        "во",
        "все",
        "всё",
        "вы",
        "где",
        "для",
        "до",
        "его",
        "ее",
        "ещё",
        "еще",
        "её",
        "же",
        "за",
        "и",
        "из",
        "или",
        "их",
        "к",
        "как",
        "какие",
        "какой",
        "когда",
        "который",
        "которая",
        "которые",
        "ли",
        "мне",
        "можно",
        "может",
        "мой",
        "мы",
        "на",
        "над",
        "надо",
        "не",
        "нет",
        "но",
        "нужно",
        "о",
        "об",
        "он",
        "она",
        "они",
        "от",
        "перед",
        "по",
        "под",
        "после",
        "почему",
        "при",
        "с",
        "себя",
        "со",
        "так",
        "также",
        "там",
        "то",
        "только",
        "тут",
        "у",
        "уже",
        "через",
        "что",
        "чтобы",
        "эта",
        "эти",
        "это",
        "этот",
        "я",
    ]],
    has_compounds: false,
};

/// A language with Latin letters. A text in one looks like English at first.
struct Latin {
    words: Spaced,
    /// Small words that no other language here has, and that English hardly has.
    own: &'static [&'static str],
    /// Small words that one of them has too.
    shared: &'static [&'static str],
    /// Letters that English doesn't have.
    letters: &'static str,
}

impl Latin {
    const fn of(
        list: &'static str,
        algorithm: Algorithm,
        small: &'static [&'static [&'static str]; 2],
        letters: &'static str,
        has_compounds: bool,
    ) -> Self {
        Self {
            words: Spaced {
                list,
                algorithm,
                small,
                has_compounds,
            },
            own: small[0],
            shared: small[1],
            letters,
        }
    }
}

static LATIN: [Latin; 4] = [
    Latin::of(
        include_str!("languages/de.txt"),
        Algorithm::German,
        &[
            &[
                "aber", "alle", "als", "auch", "auf", "aus", "beim", "bitte", "dann", "dass",
                "dem", "den", "der", "diese", "dieser", "dieses", "durch", "ein", "eine", "einem",
                "einen", "einer", "fuer", "für", "geht", "gibt", "haben", "ich", "ins", "ist",
                "kann", "kein", "keine", "keinen", "koennen", "können", "lässt", "mehr", "mich",
                "mir", "mit", "muss", "nach", "nicht", "nie", "noch", "nur", "ob", "obwohl",
                "oder", "ohne", "schon", "sich", "sie", "sind", "soll", "sollte", "statt", "trotz",
                "ueber", "und", "unter", "vom", "von", "vor", "warum", "welche", "welcher", "wenn",
                "werden", "wie", "wir", "wird", "wo", "wurde", "zu", "zum", "zur", "über",
            ],
            &[
                "also", "am", "an", "bei", "da", "das", "des", "die", "er", "es", "hat", "hier",
                "im", "immer", "in", "mal", "man", "so", "um", "uns", "war", "was", "will",
            ],
        ],
        "äöüß",
        true,
    ),
    Latin::of(
        include_str!("languages/fr.txt"),
        Algorithm::French,
        &[
            &[
                "apres", "après", "au", "aussi", "avant", "avec", "avoir", "ces", "cet", "cette",
                "chez", "dans", "deux", "doit", "du", "elle", "etre", "faut", "il", "jamais", "je",
                "leur", "lors", "mes", "même", "nous", "ont", "où", "peut", "pourquoi", "puis",
                "quand", "quoi", "sont", "toujours", "tous", "une", "vers", "vous", "ça", "était",
                "être",
            ],
            &[
                "a", "alors", "aux", "car", "ce", "comme", "comment", "de", "depuis", "des",
                "dont", "en", "entre", "est", "et", "fait", "la", "le", "les", "ma", "mais", "me",
                "mon", "ne", "non", "on", "ou", "par", "pas", "plus", "pour", "que", "qui", "sa",
                "sans", "se", "ses", "si", "son", "sous", "sur", "trop", "un", "y", "à",
            ],
        ],
        "éèêàçùûîôœë",
        false,
    ),
    Latin::of(
        include_str!("languages/es.txt"),
        Algorithm::Spanish,
        &[
            &[
                "aunque", "cual", "cuando", "cuál", "cómo", "debe", "debería", "despues",
                "después", "donde", "dónde", "ella", "estas", "estos", "están", "hace", "hacer",
                "hasta", "hay", "las", "los", "mientras", "muy", "más", "pero", "puede", "pueden",
                "qué", "siempre", "sigue", "solo", "sólo", "tambien", "también", "tiene", "tras",
                "una", "unas", "unos", "ya", "yo",
            ],
            &[
                "a", "al", "antes", "cada", "como", "con", "de", "del", "desde", "dos", "el", "en",
                "entre", "era", "es", "esa", "ese", "eso", "esta", "este", "está", "ha", "han",
                "la", "le", "les", "lo", "me", "mi", "mis", "no", "nos", "nunca", "para", "por",
                "porque", "que", "se", "ser", "si", "sin", "sobre", "son", "su", "sus", "un", "y",
            ],
        ],
        "ñáíóú¿¡",
        false,
    ),
    Latin::of(
        include_str!("languages/pt.txt"),
        Algorithm::Portuguese,
        &[
            &[
                "ainda", "ao", "aos", "após", "até", "dela", "depois", "deve", "deveria", "ela",
                "ele", "enquanto", "essa", "esse", "estão", "faz", "fica", "foi", "há", "isso",
                "já", "mas", "meu", "minha", "muito", "na", "nao", "não", "nós", "onde", "pela",
                "pelo", "pode", "podem", "pra", "qual", "quando", "sempre", "seu", "seus", "sua",
                "suas", "são", "só", "também", "tem", "têm", "uma", "umas", "voce", "você", "às",
            ],
            &[
                "a", "antes", "as", "cada", "com", "como", "da", "das", "de", "desde", "do", "dos",
                "e", "em", "entre", "era", "esta", "este", "está", "eu", "mais", "me", "mesmo",
                "nas", "no", "nos", "nunca", "o", "os", "ou", "para", "por", "porque", "que", "se",
                "sem", "ser", "sobre", "um", "uns", "à", "é",
            ],
        ],
        "ãõçáéêâóíúà",
        false,
    ),
];

/// Small words of English that none of the other languages has.
const ENGLISH: &[&str] = &[
    "about", "above", "add", "after", "again", "all", "already", "and", "any", "are", "at", "be",
    "because", "been", "before", "being", "both", "but", "by", "can", "cannot", "could", "did",
    "didn", "does", "doesn", "don", "during", "each", "even", "ever", "every", "few", "fix", "for",
    "from", "get", "gets", "give", "has", "have", "her", "here", "how", "however", "if", "instead",
    "into", "is", "isn", "it", "its", "just", "let", "like", "make", "many", "more", "most", "my",
    "need", "never", "not", "now", "of", "off", "only", "other", "our", "out", "own", "please",
    "same", "should", "some", "still", "such", "than", "that", "the", "their", "them", "then",
    "there", "these", "they", "this", "through", "to", "too", "until", "up", "upon", "use", "used",
    "using", "very", "want", "way", "we", "were", "what", "when", "where", "which", "while", "who",
    "why", "with", "within", "without", "won", "would", "yet", "you", "your",
];

/// Small words of English that another language has too, or that are names in code.
const ALSO_ENGLISH: &[&str] = &[
    "a", "also", "am", "an", "as", "do", "i", "in", "me", "no", "on", "or", "so", "via", "was",
    "will",
];

impl Latin {
    /// The language of `text` if its small words tell that it is one of these, or
    /// its other words when it has no small ones of English.
    fn of_text(text: &str) -> Option<&'static Self> {
        let words = plain_words(text);
        let count = |list: &[&str]| {
            let has = |word: &&String| list.contains(&word.as_str());
            words.iter().filter(has).count()
        };
        // A small word that others have too is half a sign.
        let of_english = count(ENGLISH);
        let english = 2 * of_english + count(ALSO_ENGLISH);
        let small_of = |latin: &Self| (count(latin.own), count(latin.shared));
        let is_told = LATIN
            .iter()
            .map(small_of)
            .any(|(own, shared)| own > 0 && 2 * own + shared > english);
        let is_short = text.len() <= SHORT_TEXT;
        if !is_told && (of_english > 0 || words.len() < 2 || !is_short) {
            return None;
        }
        let mut different: Vec<&str> = words.iter().map(String::as_str).collect();
        different.sort_unstable();
        different.dedup();
        if is_short {
            remove_code(&mut different);
        }
        let signs = LATIN.iter().map(|latin| {
            let (own, shared) = small_of(latin);
            let mut signs = 2 * own + shared;
            if is_short {
                signs += 2 * latin.words.count_of(&different);
                let has_letter = |word: &String| word.contains(|c| latin.letters.contains(c));
                signs += usize::from(words.iter().any(has_letter));
            }
            (signs, latin)
        });
        // Of equal ones the first.
        let (signs, latin) = signs.rev().max_by_key(|(signs, _)| *signs)?;
        (is_told || (signs >= 3 && signs > english)).then_some(latin)
    }
}

impl Spaced {
    fn is_small(&self, word: &str) -> bool {
        self.small.iter().any(|list| list.contains(&word))
    }

    /// What the list has for words that begin like one of `text`, and for what
    /// compounds of it can be made of.
    fn names_for(&self, text: &str) -> Names {
        let mut begin: HashSet<Beginning> = HashSet::new();
        for word in words_of(text) {
            let word = without_accents(&word.to_lowercase());
            begin.extend(beginning(&word));
            if self.has_compounds && word.len() >= 2 * SHORTEST_IN_COMPOUND {
                begin.extend(
                    word.char_indices()
                        .filter_map(|(at, _)| beginning(&word[at..])),
                );
            }
        }
        let stemmer = Stemmer::create(self.algorithm);
        names_by_word(&[self.list], |phrase| {
            let Some(first) = words_of(phrase).find(|word| !self.is_small(word)) else {
                return Vec::new();
            };
            let spells: &[fn(&str) -> String] = if phrase.is_ascii() {
                &[str::to_string]
            } else {
                // People leave accents out, or write "ue" for "ü".
                &[|word| word.replace('ё', "е"), without_accents, with_e]
            };
            let mut keys: Vec<String> = Vec::new();
            for spell in spells {
                let first = beginning(&without_accents(&spell(first)));
                if !first.is_some_and(|first| begin.contains(&first)) {
                    continue;
                }
                let words = words_of(phrase).filter(|word| !self.is_small(word));
                let words = words.map(|word| without_accents(&stemmer.stem(&spell(word))));
                let key = words.collect::<Vec<_>>().join(" ");
                if key.chars().count() > 2 && !keys.contains(&key) {
                    keys.push(key);
                }
            }
            keys
        })
    }

    fn stem(&self, word: &str) -> String {
        if word.len() > LONGEST_STEMMED {
            return word.to_string();
        }
        let word = word.to_lowercase().replace('ё', "е");
        without_accents(&Stemmer::create(self.algorithm).stem(&word))
    }

    /// How many of `words` the list has.
    fn count_of(&self, words: &[&str]) -> usize {
        let words = words.iter().filter(|word| !self.is_small(word));
        let words: Vec<&str> = words.copied().collect();
        if words.is_empty() {
            return 0;
        }
        let names = self.names_for(&words.join(" "));
        let has = |word: &&&str| {
            names.contains_key(&self.stem(word)) || self.compound(&names, word).is_some()
        };
        words.iter().filter(has).count()
    }

    /// Adds the first word or phrase of `text` to `parts`. Returns its length.
    fn first_of<'t>(&self, names: &Names, text: &'t str, parts: &mut Vec<Part<'t>>) -> usize {
        let length = length_of_name(text);
        let word = &text[..length];
        if is_code(text, length) {
            parts.push(Part::AsIs(word));
            return length;
        }
        // The ends of the first words of a phrase, each with the key until there.
        let mut phrases: Vec<(usize, String)> = Vec::new();
        let mut at = 0;
        while phrases.len() < LONGEST_PHRASE {
            let length = length_of_name(&text[at..]);
            if is_code(&text[at..], length) {
                break;
            }
            let word = &text[at..at + length];
            let mut key = phrases.last().map_or(String::new(), |(_, key)| key.clone());
            if !self.is_small(&word.to_lowercase()) {
                if !key.is_empty() {
                    key.push(' ');
                }
                key.push_str(&self.stem(word));
            } else if phrases.is_empty() {
                break;
            }
            at += word.len();
            phrases.push((at, key));
            if !text[at..].starts_with(' ') {
                break;
            }
            at += 1;
        }
        if phrases.is_empty() {
            parts.push(Part::AsIs(" "));
            return length;
        }
        for (end, key) in phrases.iter().rev() {
            if let Some(names) = names.get(key) {
                parts.push(Part::Known(names.clone()));
                return *end;
            }
        }
        match self.compound(names, word) {
            Some(words) => parts.extend(words.into_iter().map(|names| Part::Known(names.clone()))),
            None => parts.push(Part::Unknown(word)),
        }
        length
    }

    /// The names for each word of one such as "Anmeldeseite", if the list has them all.
    fn compound<'n>(&self, names: &'n Names, word: &str) -> Option<Vec<&'n Vec<&'static str>>> {
        let lengths = 2 * SHORTEST_IN_COMPOUND..=LONGEST_COMPOUND;
        if !self.has_compounds || !lengths.contains(&word.len()) {
            return None;
        }
        // Only ASCII is left of what the list has, and so each letter is a byte.
        let word = without_accents(&word.to_lowercase());
        let mut words = Vec::new();
        (word.is_ascii() && self.split(names, &word, &mut words)).then(|| {
            words.reverse();
            words
        })
    }

    /// Adds the names for each word that `compound` is made of to `words`, the last
    /// one first. `false` if the list hasn't got them all.
    fn split<'n>(
        &self,
        names: &'n Names,
        compound: &str,
        words: &mut Vec<&'n Vec<&'static str>>,
    ) -> bool {
        const LONGEST_ENDING: usize = 3;
        (SHORTEST_IN_COMPOUND..=compound.len()).rev().any(|end| {
            let (word, rest) = compound.split_at(end);
            let Some(known) = names.get(word).or_else(|| names.get(&self.stem(word))) else {
                return false;
            };
            // What joins two words is no part of them: "Verbindung-s-fehler".
            let is_all = rest.len() <= LONGEST_ENDING
                || (0..=2).any(|joint| self.split(names, &rest[joint..], words));
            if is_all {
                words.push(known);
            }
            is_all
        })
    }
}

/// Leaves in `words`, which are in small letters, only those that aren't words of code too.
fn remove_code(words: &mut Vec<&str>) {
    let begin: HashSet<Option<Beginning>> = words
        .iter()
        .map(|word| beginning(&without_accents(word)))
        .collect();
    let names = LATIN.iter().flat_map(|latin| entries(latin.words.list));
    let of_code: HashSet<String> = names
        .filter(|(name, _)| begin.contains(&beginning(name)))
        .map(|(name, _)| as_in_index(name))
        .collect();
    words.retain(|word| {
        let plain = without_accents(word);
        plain.len() > 2 && !of_code.contains(&as_in_index(&plain))
    });
}

/// The words of `text` in small letters, without names in code and without what is
/// quoted: that can be in another language than the rest.
fn plain_words(text: &str) -> Vec<String> {
    // "GET" and "MIT" are neither "get" nor the German "mit".
    let all_is_large = !text.contains(char::is_lowercase);
    let is_short_form = |word: &str| {
        !all_is_large && word.chars().nth(1).is_some() && word.chars().all(char::is_uppercase)
    };
    let mut words = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let length = length_of_name(rest);
        let word = &rest[..length];
        if length > 0 && !is_code(rest, length) && !is_short_form(word) {
            words.push(word.to_lowercase());
        }
        let quote = quote_at_start(rest).map_or(c.len_utf8(), str::len);
        rest = &rest[if length > 0 { length } else { quote }..];
    }
    words
}

/// What `text` begins with in quotes, and with them.
fn quote_at_start(text: &str) -> Option<&str> {
    const QUOTES: [(char, char); 5] = [('`', '`'), ('"', '"'), ('“', '”'), ('„', '“'), ('«', '»')];
    const LONGEST_QUOTE: usize = 200;
    let start = text.chars().next()?;
    let (_, end) = QUOTES.iter().find(|(quote, _)| *quote == start)?;
    let quote = text.char_indices().skip(1).take(LONGEST_QUOTE);
    let mut line = quote.take_while(|(_, c)| *c != '\n');
    let (at, end) = line.find(|(_, c)| c == end)?;
    Some(&text[..at + end.len_utf8()])
}

/// The code in backticks that `text` begins with. In another language it isn't code.
fn code_at_start(text: &str) -> Option<&str> {
    let quote = text.starts_with('`').then(|| quote_at_start(text))?;
    quote.filter(|code| code.is_ascii())
}

/// Whether the first `length` bytes of `text` are a name in code: `saveFile`, `save()`.
fn is_code(text: &str, length: usize) -> bool {
    text[length..].starts_with('(') || !is_plain_word(&text[..length])
}

/// Whether it isn't a name such as `saveFile`, `save_file` or `file.txt`.
fn is_plain_word(word: &str) -> bool {
    let mut previous_is_small = false;
    !word.is_empty()
        && word.chars().all(|c| {
            let starts_part = previous_is_small && c.is_uppercase();
            previous_is_small = c.is_lowercase();
            (c.is_alphabetic() || is_mark(c)) && !starts_part
        })
}

fn words_of(phrase: &str) -> impl Iterator<Item = &str> {
    let words = phrase.split(|c: char| !c.is_alphabetic() && !is_mark(c));
    words.filter(|word| !word.is_empty())
}

/// `word`, which is in small letters, as people write it without accents.
fn without_accents(word: &str) -> String {
    let mut plain = String::with_capacity(word.len());
    for c in word.chars() {
        let letter = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => "a",
            'ç' => "c",
            'è' | 'é' | 'ê' | 'ë' => "e",
            'ì' | 'í' | 'î' | 'ï' => "i",
            'ñ' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => "o",
            'ù' | 'ú' | 'û' | 'ü' => "u",
            'ß' => "ss",
            'ё' => "е",
            'œ' => "oe",
            _ if is_mark(c) => "",
            _ => {
                plain.push(c);
                ""
            }
        };
        plain.push_str(letter);
    }
    plain
}

/// German `word` as it is written where a keyboard has no "ü".
fn with_e(word: &str) -> String {
    let word = word.replace('ä', "ae").replace('ö', "oe");
    without_accents(&word.replace('ü', "ue"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of `text` in English for a project in which each of `files` is in
    /// a file, the earlier in more. All letters are small.
    fn english(text: &str, files: &[&str]) -> Vec<String> {
        let question = Question::of(text).unwrap_or_else(|| panic!("taken for English: {text}"));
        let files_with = |word: &str| {
            let word = as_in_index(word);
            let at = files.iter().position(|file| as_in_index(file) == word);
            at.map_or(0, |at| (files.len() - at) as u32)
        };
        let english = question.in_english(files_with).to_lowercase();
        let words = english.split(|c: char| c.is_whitespace() || "?？¿'-,，`".contains(c));
        let words = words.filter(|word| !word.is_empty());
        words.map(String::from).collect()
    }

    fn language(text: &str) -> Option<&'static str> {
        let latin = Latin::of_text(text)?;
        let at = LATIN.iter().position(|other| std::ptr::eq(other, latin));
        at.map(|at| ["German", "French", "Spanish", "Portuguese"][at])
    }

    #[test]
    fn a_question_gets_the_words_of_the_code() {
        // "Close the dropdown", and "Where is the password validated?"
        let dropdown = ["close", "dropdown"];
        let password = ["password", "validate"];
        for (text, files) in [
            ("关闭下拉菜单", dropdown),
            ("關閉下拉選單", dropdown),
            ("ドロップダウンを閉じる", dropdown),
            ("드롭다운 닫기", dropdown),
            ("Закрыть выпадающий список", dropdown),
            ("Das Dropdown schließen", dropdown),
            ("Fermer le menu déroulant", dropdown),
            ("Cerrar el menú desplegable", dropdown),
            ("Fechar o menu suspenso", dropdown),
            ("在哪里验证密码？", password),
            ("パスワードはどこで検証されますか？", password),
            ("비밀번호는 어디에서 검증합니까?", password),
            ("ตรวจสอบรหัสผ่านที่ไหน", password),
            ("Где валидация пароля?", password),
            ("Wo wird das Passwort validiert?", password),
            ("Où le mot de passe est-il validé ?", password),
            ("¿Dónde se valida la contraseña?", ["password", "valid"]),
            ("Onde a senha é validada?", password),
        ] {
            let mut english = english(text, &files);
            english.sort();
            assert_eq!(english, files, "{text}");
        }
    }

    #[test]
    fn of_several_words_the_one_of_the_project_is_taken() {
        let question = "файл загрузки";
        assert_eq!(english(question, &["download"]), ["file", "download"]);
        assert_eq!(
            english(question, &["upload", "download"]),
            ["file", "upload"]
        );
        // The project has none: the one that is most usual in code.
        assert_eq!(english(question, &[]).len(), 2);
        // What no list has can be a name.
        assert_eq!(english("файл Zustand", &[]), ["file", "zustand"]);
        assert_eq!(english("Datei und Zwiebelkuchen", &[]), ["file"]);
        let with_it = english("Datei und Zwiebelkuchen", &["zwiebelkuchen"]);
        assert_eq!(with_it, ["file", "zwiebelkuchen"]);
    }

    #[test]
    fn code_in_a_question_stays_as_it_is() {
        let german = "Der Fehler in `save_file` bei src/cart.rs Zeile 12 mit SessionId, v2.3";
        let question = Question::of(german).unwrap();
        let english = question.in_english(|_| 0);
        for code in ["`save_file`", " src/cart.rs ", " 12 ", "SessionId, v2.3"] {
            assert!(english.contains(code), "{english}");
        }
        // "kind" is "child" in German, and "comment" says nothing in French.
        for (text, code) in [
            ("Der Fehler in `kind` ist da", "`kind`"),
            ("Der Fehler in Kind::new ist da", "Kind::new"),
            ("Où est `comment` dans le code ?", "`comment`"),
            ("Il faut fermer le menu deroulant()", "deroulant("),
        ] {
            let english = Question::of(text).unwrap().in_english(|_| 0);
            assert!(english.contains(code), "{english}");
        }
        let chinese = "修复useFormState的bug，版本v2.3";
        let question = Question::of(chinese).unwrap();
        let english = question.in_english(|_| 0);
        for code in [" useFormState ", "bug，", " v2.3"] {
            assert!(english.contains(code), "{english}");
        }
    }

    #[test]
    fn a_word_is_known_in_all_its_forms() {
        for (texts, files) in [
            (
                // With and without the letters that not every keyboard has.
                [
                    "Größenänderung der Schaltfläche",
                    "Groessenaenderung der Schaltflaeche",
                ],
                ["resize", "button"],
            ),
            (
                ["la configuración de sesión", "la configuracion de sesion"],
                ["configuration", "session"],
            ),
            (
                ["счётчик запросов", "счетчик запроса"],
                ["counter", "request"],
            ),
            (
                ["サーバーのキャッシュ", "サーバのキャッシュ"],
                ["server", "cache"],
            ),
        ] {
            for text in texts {
                assert_eq!(english(text, &files), files, "{text}");
            }
        }
    }

    #[test]
    fn a_german_word_can_be_made_of_several() {
        let files = ["login", "page", "connection", "error"];
        let both = "Die Anmeldeseite zeigt den Verbindungsfehler";
        assert_eq!(english(both, &files), files);
        // No matter how long a word without sense is.
        let long = format!("Die Anmeldeseite ist {}x", "listen".repeat(20_000));
        assert_eq!(english(&long, &files), ["login", "page"]);
        // The stem of such a one would take minutes.
        let long = format!("Die Anmeldeseite ist {}", "ä".repeat(1_000_000));
        assert_eq!(english(&long, &files), ["login", "page"]);
    }

    #[test]
    fn a_text_of_any_characters_comes_to_an_end() {
        let all: String = (0..0x2_0000).filter_map(char::from_u32).collect();
        let german: String = all.chars().flat_map(|c| [c, ' ']).collect();
        for text in [
            &all,
            &format!("das ist {german}"),
            &format!("das ist {all}"),
        ] {
            let english = Question::of(text).unwrap().in_english(|_| 1);
            assert!(english.contains('҂') && english.contains('€'));
        }
    }

    #[test]
    fn small_words_tell_the_language() {
        for (name, texts) in [
            (
                "German",
                [
                    "Was macht diese Funktion?",
                    "Fehler beim Speichern",
                    "Größe ändern",
                ],
            ),
            (
                "French",
                [
                    "On ne voit plus la liste",
                    "Erreur de connexion",
                    "mot de passe oublié",
                ],
            ),
            (
                "Spanish",
                [
                    "No se guardan los cambios",
                    "Error al guardar",
                    "configuración guardada",
                ],
            ),
            (
                "Portuguese",
                [
                    "Não consigo salvar o arquivo",
                    "Botão de login",
                    "Remover o uso de Optional",
                ],
            ),
        ] {
            for text in texts {
                assert_eq!(language(text), Some(name), "{text}");
            }
        }
        for german in [
            "Meldung \"Chat took too long to get ready\" in der Konsole",
            "Fehler bei GET Anfrage",
            "DAS MENÜ WIRD NICHT GESCHLOSSEN",
        ] {
            assert_eq!(language(german), Some("German"), "{german}");
        }
        let via = "Autenticação via token";
        assert_eq!(language(via), Some("Portuguese"));
    }

    #[test]
    fn english_stays_english() {
        for text in [
            "Crash on startup",
            "Was this fixed in version 2?",
            "On main as in dev",
            "Die Hard mode",
            "add support for des encryption",
            "no such file",
            "a la carte",
            "error in con.log",
            "user.com and example.com",
            "login page broken",
            "flickering minimap tooltip",
            "el niño data is not loaded in the map",
            "The word \"für\" isn't shown",
            "`über den` is not found",
            "Handling `{0}` in `hono/jsx`",
            "Use MIT license",
            "Replace NA with null",
            "Fix the solo button",
            "Add a comment on non-null fields",
            "OK",
            "",
        ] {
            assert!(Question::of(text).is_none(), "{text}");
        }
    }

    #[test]
    fn a_small_word_is_in_the_right_list() {
        for (i, latin) in LATIN.iter().enumerate() {
            for word in latin.own {
                let others = LATIN.iter().enumerate().filter(|(j, _)| *j != i);
                for (_, other) in others {
                    assert!(!other.words.is_small(word), "{word} is in two languages");
                }
                assert!(!ALSO_ENGLISH.contains(word), "{word} is English too");
                assert!(!latin.shared.contains(word), "{word}");
            }
            for word in ENGLISH {
                assert!(!latin.words.is_small(word), "{word}");
            }
        }
    }

    #[test]
    fn the_lists_are_as_they_should_be() {
        let joined = [&CHINESE, &JAPANESE, &KOREAN, &THAI];
        let spaced = LATIN.iter().map(|latin| latin.words.list);
        let all = joined.iter().flat_map(|list| list.lists).copied();
        for list in all.chain(spaced).chain([RUSSIAN.list]) {
            assert!(entries(list).count() > 3_000);
            for line in list.lines() {
                let (name, words) = line.split_once(' ').expect(line);
                assert!(name.chars().all(|c| c.is_ascii_lowercase()), "{line}");
                assert!(words
                    .split(',')
                    .all(|word| word.trim() == word && !word.is_empty()));
            }
        }
        for (_, mut words) in joined
            .iter()
            .flat_map(|list| list.lists)
            .flat_map(|l| entries(l))
        {
            assert!(words.all(|word| word.chars().count() <= LONGEST_JOINED));
        }
    }
}
