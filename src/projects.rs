//! The map of the projects on this computer that use Axil.
//!
//! One file for each user, `projects.toml` in Axil's settings folder (see
//! [`map_path`]). It says which projects there are and where, so that an agent
//! at work in one of them can ask the database of another. It holds no records
//! and no code: those stay in each project's own database, and are read only
//! when somebody asks for that project by its name.
//!
//! A project gets on the map by itself ([`join`]). One that is marked as
//! private ([`set_private`]) isn't on it. The mark is a file in the project and
//! not an entry of the map, so no process that writes the map can lose it.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The variable that names another file for the map, or `off` for none.
pub const PROJECTS_ENV: &str = "AXIL_PROJECTS";

/// The longest text a project says about itself, in characters.
const ABOUT_CHARS: usize = 120;

/// How long [`join`] waits for another process that writes the map.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// A project on the map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Project {
    /// The name of its folder.
    pub name: String,
    /// The name in its `Cargo.toml`, `package.json`, `pyproject.toml` or
    /// `go.mod`, if that is another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Its folder: whole, with forward slashes.
    pub root: String,
    /// What it is written in, as its manifest tells: `rust`, `typescript` …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// What it is, as its manifest describes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// The day it was last at work (`2026-12-30`).
    pub last_seen: String,
}

impl Project {
    /// The project's database.
    pub fn db(&self) -> PathBuf {
        db_of(Path::new(&self.root))
    }

    /// Whether its database is there. A project on a drive that isn't
    /// connected, or one that was moved, stays on the map without it.
    pub fn is_there(&self) -> bool {
        self.db().is_file()
    }

    /// Whether it is marked as private, which takes it off the map only when
    /// it is next at work.
    pub fn is_private(&self) -> bool {
        is_private(Path::new(&self.root))
    }

    /// The names that it is asked for by.
    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name.as_str()).chain(self.package.as_deref())
    }
}

/// The projects of this computer, in the order of their names.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProjectMap {
    /// Every project but the private ones.
    #[serde(default, rename = "project")]
    pub projects: Vec<Project>,
}

/// Why the map has no answer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProjectError {
    /// The map is switched off, or this user has no settings folder.
    #[error("there is no map of the projects here ({PROJECTS_ENV} is off, or no settings folder was found)")]
    Off,
    /// The map can't be read or written.
    #[error("the map of the projects, {}: {reason}", path.display())]
    Unusable {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        reason: String,
    },
    /// No project has this name.
    #[error("no project '{name}' is known here. {}", known_names(known))]
    Unknown {
        /// What was asked for.
        name: String,
        /// The names there are.
        known: Vec<String>,
    },
    /// Several projects have this name.
    #[error("several projects are called '{name}', so give the folder instead: {}", roots.join(", "))]
    Several {
        /// What was asked for.
        name: String,
        /// Their folders.
        roots: Vec<String>,
    },
    /// The project's database isn't where the map says.
    #[error("the project '{name}' has no Axil database at {root} (moved, deleted, or on a drive that isn't connected)")]
    Gone {
        /// Its name.
        name: String,
        /// Its folder on the map.
        root: String,
    },
    /// Another process holds the project's database.
    #[error("the database of the project '{name}' is in use, most likely by an MCP server that runs there, so asking again may not help. Its files are in {root}")]
    Busy {
        /// Its name.
        name: String,
        /// Its folder.
        root: String,
    },
}

fn known_names(known: &[String]) -> String {
    match known {
        [] => "A project gets on the map at `axil install`, or when an AI session starts in it."
            .into(),
        known => format!("There are: {}", known.join(", ")),
    }
}

/// What became of a project that wanted to [`join`] the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Joined {
    /// It is on the map.
    Yes,
    /// It is marked as private.
    Private,
    /// It isn't one to be found by others: a temporary folder, a second
    /// working copy that git made of a project, or no project at all.
    NotOne,
}

/// The file of the map, or `None` without one: [`PROJECTS_ENV`] is `off`, or
/// the user has no settings folder.
///
/// - Linux: `$XDG_CONFIG_HOME/axil/projects.toml`, or `~/.config/axil/projects.toml`
/// - macOS: `~/Library/Application Support/axil/projects.toml`
/// - Windows: `%APPDATA%/axil/projects.toml`
pub fn map_path() -> Option<PathBuf> {
    if let Some(set) = std::env::var_os(PROJECTS_ENV).filter(|set| !set.is_empty()) {
        return (set != "off").then(|| PathBuf::from(set));
    }
    // A folder relative to wherever the program runs is none.
    let whole = |set: std::ffi::OsString| Some(PathBuf::from(set)).filter(|set| set.is_absolute());
    let settings = if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").and_then(whole)?
    } else if cfg!(target_os = "macos") {
        crate::home_dir()?.join("Library/Application Support")
    } else {
        match std::env::var_os("XDG_CONFIG_HOME").and_then(whole) {
            Some(set) => set,
            None => crate::home_dir()?.join(".config"),
        }
    };
    Some(settings.join("axil").join("projects.toml"))
}

impl ProjectMap {
    /// This user's map. Empty when there is none yet.
    pub fn load() -> Result<Self, ProjectError> {
        Self::load_from(&map_path().ok_or(ProjectError::Off)?)
    }

    fn load_from(path: &Path) -> Result<Self, ProjectError> {
        let unusable = |reason: String| ProjectError::Unusable {
            path: path.to_path_buf(),
            reason,
        };
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| unusable(e.message().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(unusable(e.to_string())),
        }
    }

    /// The project called `name`: by its folder's name, its package's name, or
    /// the path of its folder. Capital letters don't matter in a name. Of
    /// several with one name, the only one that is there is meant: a project
    /// that was moved leaves its old place on the map.
    pub fn find(&self, name: &str) -> Result<&Project, ProjectError> {
        let mut called = self.called(name);
        // Marked by hand, or by another computer, it is still on the map.
        called.retain(|project| !project.is_private());
        let there: Vec<&Project> = called.iter().copied().filter(|p| p.is_there()).collect();
        match (&called[..], &there[..]) {
            (_, [project]) => Ok(project),
            ([], _) => Err(ProjectError::Unknown {
                name: name.trim().into(),
                known: {
                    let open = self.projects.iter().filter(|p| !p.is_private());
                    open.map(|p| p.name.clone()).collect()
                },
            }),
            ([project], []) => Err(ProjectError::Gone {
                name: project.name.clone(),
                root: project.root.clone(),
            }),
            _ => {
                let meant = if there.is_empty() { &called } else { &there };
                Err(ProjectError::Several {
                    name: name.trim().into(),
                    roots: meant.iter().map(|p| p.root.clone()).collect(),
                })
            }
        }
    }

    /// Every project that `name` can mean, there or not.
    fn called(&self, name: &str) -> Vec<&Project> {
        let name = name.trim();
        // A package's name can hold a slash too (`@acme/shop`). The path as
        // it is on the map comes first: its folder may have become a link to
        // another one.
        let path = name.contains(['/', '\\']);
        let literal = name.replace('\\', "/");
        let literal = literal.trim_end_matches('/');
        let on_map = |project: &&Project| path && same_place(&project.root, literal);
        let exact: Vec<&Project> = self.projects.iter().filter(on_map).collect();
        if !exact.is_empty() {
            return exact;
        }
        let asked = path.then(|| place(Path::new(name)));
        let is = |project: &&Project| {
            let mut names = project.names();
            names.any(|own| same_word(own, name))
                || asked
                    .as_ref()
                    .is_some_and(|asked| same_place(&project.root, asked))
        };
        self.projects.iter().filter(is).collect()
    }

    /// What to give `--project` for `project`: its name, or its folder when
    /// another project on the map has that name too.
    pub fn asked_by<'a>(&self, project: &'a Project) -> &'a str {
        // A prompt hook asks this, so it doesn't look at any drive.
        match self.called(&project.name).len() {
            1 => &project.name,
            _ => &project.root,
        }
    }

    /// The projects that `text` speaks of, but for the one at `here`.
    ///
    /// A name counts as a word of its own, not as part of a path or of another
    /// name. A name that people also use for a part of any project (`api`,
    /// `docs`) counts only beside a word such as "project", or in quotes.
    pub fn named_in(&self, text: &str, here: &Path) -> Vec<&Project> {
        let here = place(here);
        let ends = both_ends(text);
        let text = ends.as_ref();
        let others = self
            .projects
            .iter()
            .filter(|project| !same_place(&project.root, &here));
        let slashed = text.replace('\\', "/");
        let spaced = with_spaces(text);
        let mut spans: Vec<(std::ops::Range<usize>, &Project)> = Vec::new();
        for project in others {
            let paths =
                places(&slashed, &project.root).filter(|at| ends_a_folder(&slashed[at.end..]));
            let names = project
                .names()
                .flat_map(|name| spoken_of(text, &spaced, name));
            spans.extend(paths.chain(names).map(|at| (at, project)));
        }
        // Of two that begin together the longer one is first, so what is part
        // of another comes after it.
        spans.sort_by_key(|(at, _)| (at.start, std::cmp::Reverse(at.end)));
        let mut named: Vec<&Project> = Vec::new();
        let mut widest = 0..0;
        for (at, project) in spans {
            // "axil atlas" speaks of `axil-atlas`, not of `axil`.
            if at.end <= widest.end && at != widest {
                continue;
            }
            widest = at;
            if named.iter().all(|known| known.root != project.root) {
                named.push(project);
            }
        }
        named
    }
}

/// Names that say which part of a project is meant, more often than which
/// project.
const EVERYDAY: &str = "\
    admin agent android api app apps auth backend base blog bot build cli \
    client code common config core dashboard data database demo deploy desktop \
    dev docs engine example examples extension frontend game github home infra \
    ios landing lib library main mobile model models monorepo notes package \
    packages platform playground plugin portal portfolio project projects \
    prototype repo sample sandbox scripts sdk server service services shared \
    shop site src store temp template test tests tmp tool tools ui utils web \
    webapp website work workspace";

/// "Project" and "repository" in languages that put a space between words.
/// Each can have an "s" at its end.
const PROJECT_WORDS: &str = "\
    project repo repository repositories codebase projet dépôt proyecto \
    repositorio progetto progetti projeto repositório proje projesi projede \
    projenin projeyi proyek proyeknya репозиторий репозитория репозитории \
    репозиторию 프로젝트 저장소 مشروع المشروع प्रोजेक्ट";

/// Those that take many endings: "Projektes", "проекте".
const PROJECT_STEMS: &str = "projekt проект";

/// Endings that make another word of a stem: "Projektion", "проектор".
const OTHER_ENDINGS: &[&str] = &["ion", "or", "il", "id", "ids", "dir", "ор"];

/// The same in languages that don't, and what is written as two words.
const PROJECT_SIGNS: &[&str] = &[
    "项目",
    "專案",
    "仓库",
    "プロジェクト",
    "リポジトリ",
    "프로젝트",
    "저장소",
    "โปรเจกต์",
    "โปรเจ็กต์",
    "โปรเจค",
    "โปรเจ็ค",
    "โครงการ",
    "dự án",
    "Dự án",
];

/// What may stand between "project" and the project's name. Not "is" or "of":
/// "this project is shared", "a repo of scripts".
const LINKING_WORDS: &str = "\
    called named de del da do di della du des von der namens llamado llamada \
    appelé appelée chiamato chamado под названием";

/// The same between a name and one of [`PROJECT_SIGNS`]: "a project called …".
const LINKING_SIGNS: &[&str] = &["的", "の", "という", "라는", "이라는"];

/// Where a sentence, or a part of one, ends.
const STOPS: &str = ".?!,;\n。？！，、；؟،।";

/// The quotes that a name can stand in.
const QUOTES: &[(char, char)] = &[
    ('`', '`'),
    ('"', '"'),
    ('\'', '\''),
    ('“', '”'),
    ('„', '“'),
    ('„', '”'),
    ('‘', '’'),
    ('«', '»'),
    ('»', '«'),
    ('「', '」'),
    ('『', '』'),
    ('《', '》'),
];

/// Whether `c` goes on with a word that it stands beside. A letter of a
/// language without spaces between words doesn't: those have no capitals.
fn goes_on(c: char) -> bool {
    c.is_ascii_alphanumeric() || c.is_lowercase() || c.is_uppercase()
}

/// `text`, or only its two ends when it is long: a person's own words stand
/// before or after what they paste.
fn both_ends(text: &str) -> std::borrow::Cow<'_, str> {
    const END: usize = 8 * 1024;
    if text.len() <= 2 * END {
        return text.into();
    }
    let (mut head, mut tail) = (END, text.len() - END);
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n{}", &text[..head], &text[tail..]).into()
}

/// `axil-atlas` is also written "axil atlas". Both signs are one byte long, so
/// a place in the one text is the same place in the other.
fn with_spaces(text: &str) -> String {
    text.replace(['-', '_'], " ")
}

/// Whether the folder that a path names ends where `rest` begins.
fn ends_a_folder(rest: &str) -> bool {
    let mut rest = rest.chars();
    let (next, then) = (rest.next(), rest.next());
    let more = |c: char| goes_on(c) || c == '-' || c == '_';
    !next.is_some_and(more) && !(next == Some('.') && then.is_some_and(more))
}

/// Where `text` speaks of a project called `name`; `spaced` is `text`
/// [`with_spaces`].
fn spoken_of(text: &str, spaced: &str, name: &str) -> Vec<std::ops::Range<usize>> {
    if name.chars().count() < 2 {
        return Vec::new();
    }
    let everyday = EVERYDAY.split(' ').any(|word| same_word(word, name));
    let means_it = |at: &std::ops::Range<usize>| {
        let (before, after) = (&text[..at.start], &text[at.end..]);
        // "im Ledger-Projekt"
        if after.strip_prefix('-').is_some_and(starts_with_project) {
            return !before.chars().next_back().is_some_and(joined);
        }
        let last = before.chars().next_back();
        let mut rest = after.chars();
        let (next, then) = (rest.next(), rest.next());
        let part_of_more = last.is_some_and(|c| joined(c) || c == '.')
            || next.is_some_and(|c| joined(c) || c == '(')
            // `axil.toml`, `api::get`, but not the end of a sentence.
            || (matches!(next, Some('.' | ':'))
                && then.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'));
        !part_of_more && (!everyday || quoted(before, after) || beside_project_word(before, after))
    };
    places(spaced, &with_spaces(name))
        .filter(means_it)
        .collect()
}

/// Whether `c` makes one name of what stands on both sides of it.
fn joined(c: char) -> bool {
    goes_on(c) || "-_/\\@".contains(c)
}

fn quoted(before: &str, after: &str) -> bool {
    let around = |before: &str, after: &str, open: char| {
        let (last, next) = (before.chars().next_back(), after.chars().next());
        last == Some(open)
            && QUOTES
                .iter()
                .any(|pair| Some(pair.1) == next && pair.0 == open)
    };
    QUOTES.iter().any(|(open, _)| around(before, after, *open))
        // French puts a space inside.
        || around(before.trim_end(), after.trim_start(), '«')
}

/// Whether a word for "project" stands beside a name, given the text on both
/// sides of it.
fn beside_project_word(before: &str, after: &str) -> bool {
    let (before, after) = (last_clause(before), first_clause(after));
    let is_link = |word: &&str| {
        let word = word.to_lowercase();
        // "the project (api)", "le projet : api"
        word.chars().all(|c| "([:".contains(c)) || LINKING_WORDS.split(' ').any(|w| w == word)
    };
    let mut back = before.split_whitespace().rev().take(3).skip_while(is_link);
    if back.next().is_some_and(is_project_word) || starts_with_project(after) {
        return true;
    }
    let is_open = |c: char| c.is_whitespace() || "([（【".contains(c);
    let is_close = |c: char| c.is_whitespace() || ")]）】".contains(c);
    let (before, after) = (
        before.trim_end_matches(is_open),
        after.trim_start_matches(is_close),
    );
    let linked = LINKING_SIGNS
        .iter()
        .find_map(|link| after.strip_prefix(link));
    PROJECT_SIGNS.iter().any(|sign| {
        before.ends_with(sign)
            || after.starts_with(sign)
            || linked.is_some_and(|after| after.starts_with(sign))
    })
}

/// Whether the character `c` at `at` ends a sentence, or a part of one. The
/// dots in "project.toml" and "v1.2" don't.
fn is_stop(text: &str, at: usize, c: char) -> bool {
    STOPS.contains(c)
        && (!c.is_ascii() || c == '\n' || {
            let next = text[at + c.len_utf8()..].chars().next();
            next.is_none_or(char::is_whitespace)
        })
}

fn last_clause(text: &str) -> &str {
    let mut chars = text.char_indices().rev();
    let stop = chars.find(|(at, c)| is_stop(text, *at, *c));
    stop.map_or(text, |(at, c)| &text[at + c.len_utf8()..])
}

fn first_clause(text: &str) -> &str {
    let stop = text.char_indices().find(|(at, c)| is_stop(text, *at, *c));
    stop.map_or(text, |(at, _)| &text[..at])
}

/// Whether `text`, which comes after a name, begins with a word for "project".
fn starts_with_project(text: &str) -> bool {
    let is_close = |word: &&str| word.chars().all(|c| ")]".contains(c));
    let word = text.split_whitespace().find(|word| !is_close(word));
    // "the api project's config". Before a name it says something else: "this
    // project's docs".
    word.is_some_and(|word| {
        let word = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        let owner = word.strip_suffix("'s").or(word.strip_suffix("’s"));
        is_project_word(owner.unwrap_or(word))
    })
}

/// Whether `word` is one for "project", but not "projection", "report" or
/// "project_id".
fn is_project_word(word: &str) -> bool {
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    let one = word.strip_suffix('s').unwrap_or(&word);
    let mut words = PROJECT_WORDS.split_whitespace();
    if words.any(|known| known == word || known == one) {
        return true;
    }
    PROJECT_STEMS.split(' ').any(|stem| {
        word.strip_prefix(stem).is_some_and(|ending| {
            ending.chars().count() <= 3
                && ending.chars().all(char::is_alphabetic)
                && !OTHER_ENDINGS.contains(&ending)
        })
    })
}

/// The places of `what` in `text`, whatever the case of the letters.
fn places<'a>(
    text: &'a str,
    what: &'a str,
) -> impl Iterator<Item = std::ops::Range<usize>> + use<'a> {
    text.char_indices().filter_map(move |(start, _)| {
        let mut rest = text[start..].char_indices();
        // Nothing is nowhere, not everywhere.
        what.chars().next()?;
        for want in what.chars() {
            let (_, have) = rest.next()?;
            if !same_letter(have, want) {
                return None;
            }
        }
        let end = rest.next().map_or(text.len(), |(at, _)| start + at);
        Some(start..end)
    })
}

fn same_letter(a: char, b: char) -> bool {
    a == b
        || match a.is_ascii() && b.is_ascii() {
            true => a.eq_ignore_ascii_case(&b),
            false => small(a).eq(small(b)),
        }
}

/// `c` as a small letter. The Turkish "İ" becomes an "i" with a dot of its own,
/// and the Greek "Σ" has two small forms.
fn small(c: char) -> impl Iterator<Item = char> {
    let small = c.to_lowercase().filter(|c| *c != '\u{307}');
    small.map(|c| if c == 'ς' { 'σ' } else { c })
}

fn same_word(a: &str, b: &str) -> bool {
    let (mut a, mut b) = (a.chars(), b.chars());
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if same_letter(a, b) => {}
            _ => return false,
        }
    }
}

/// The database of the project at `root`.
fn db_of(root: &Path) -> PathBuf {
    root.join(".axil").join("memory.axil")
}

/// The file that marks the project at `root` as private.
fn private_mark(root: &Path) -> PathBuf {
    root.join(".axil").join("private")
}

/// Whether the project at `root` is marked as private.
pub fn is_private(root: &Path) -> bool {
    private_mark(root).exists()
}

/// Put the project at `root` on this user's map, or bring its entry up to
/// date. Writes nothing when the map already says all that.
pub fn join(root: &Path) -> Result<Joined, ProjectError> {
    join_at(&map_path().ok_or(ProjectError::Off)?, root)
}

fn join_at(map: &Path, root: &Path) -> Result<Joined, ProjectError> {
    let root = place(root);
    if is_private(Path::new(&root)) {
        forget_at(map, &root)?;
        return Ok(Joined::Private);
    }
    if !is_one(Path::new(&root)) {
        return Ok(Joined::NotOne);
    }
    let project = describe(&root);
    let says_so = |map: &ProjectMap| map.projects.contains(&project);
    if !says_so(&ProjectMap::load_from(map)?) {
        let mut joined = Joined::Yes;
        change(map, |map| {
            map.projects.retain(|other| !same_place(&other.root, &root));
            // It can have become private while this waited for its turn.
            match is_private(Path::new(&root)) {
                true => joined = Joined::Private,
                false => map.projects.push(project.clone()),
            }
        })?;
        return Ok(joined);
    }
    Ok(Joined::Yes)
}

/// Mark the project at `root` as private, which takes it off the map, or
/// take the mark away and put it back.
pub fn set_private(root: &Path, private: bool) -> Result<Joined, ProjectError> {
    let map = map_path().ok_or(ProjectError::Off)?;
    let mark = private_mark(root);
    let done = match private {
        true => std::fs::write(&mark, "This project isn't on the map of `axil projects`.\n"),
        false if mark.exists() => std::fs::remove_file(&mark),
        false => Ok(()),
    };
    done.map_err(|e| ProjectError::Unusable {
        path: mark,
        reason: e.to_string(),
    })?;
    join_at(&map, root)
}

/// Whether `record` was set to be read only in its own project, or only by
/// certain members of a team. Whoever asks from another project doesn't get
/// it. A record that says nothing about it isn't kept back.
pub fn keeps_to_itself(record: &crate::Record) -> bool {
    let set = record
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.pointer("/consent/read/kind"));
    set.is_some_and(|kind| kind != "workspace" && kind != "public")
}

/// Take the project called `name` (see [`ProjectMap::find`]) off this user's
/// map, and say where it was. Of several with that name, the one that is gone
/// is meant. One that is there comes back when it is next at work: see
/// [`set_private`].
pub fn forget(name: &str) -> Result<String, ProjectError> {
    let path = map_path().ok_or(ProjectError::Off)?;
    let map = ProjectMap::load_from(&path)?;
    let called = map.called(name);
    let gone: Vec<&Project> = called.iter().copied().filter(|p| !p.is_there()).collect();
    let root = match (&gone[..], &called[..]) {
        ([project], _) | ([], [project]) => project.root.clone(),
        ([], _) => map.find(name)?.root.clone(),
        // Not the one that is there, just because these are several.
        _ => {
            return Err(ProjectError::Several {
                name: name.trim().into(),
                roots: gone.iter().map(|p| p.root.clone()).collect(),
            })
        }
    };
    forget_at(&path, &root)?;
    Ok(root)
}

fn forget_at(map: &Path, root: &str) -> Result<(), ProjectError> {
    // Also when it isn't there now: a process that adds it may be at work.
    change(map, |map| {
        map.projects
            .retain(|project| !same_place(&project.root, root));
    })
}

/// Change the map at `path` while no other process does.
fn change(path: &Path, change: impl FnOnce(&mut ProjectMap)) -> Result<(), ProjectError> {
    let unusable = |reason: String| ProjectError::Unusable {
        path: path.to_path_buf(),
        reason,
    };
    let failed = |e: std::io::Error| unusable(e.to_string());
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(failed)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(failed)?;
    // Some network drives know no locks. Without one, two that write at once
    // can lose an entry, which comes back at that project's next session.
    let until = std::time::Instant::now() + LOCK_WAIT;
    while let Err(std::fs::TryLockError::WouldBlock) = lock.try_lock() {
        if std::time::Instant::now() > until {
            return Err(unusable("another process is writing it".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut map = ProjectMap::load_from(path)?;
    let before = map.projects.clone();
    change(&mut map);
    if map.projects == before {
        return Ok(());
    }
    map.projects
        .sort_by_cached_key(|p| (p.name.to_lowercase(), p.root.clone()));
    let text = toml::to_string_pretty(&map).map_err(|e| unusable(e.to_string()))?;
    let head = "# The projects on this computer that use Axil. `axil projects` shows and changes them.\n\n";
    // A reader finds the old map or the new one, never a half, and neither
    // does a computer that lost its power.
    let new = path.with_extension(format!("new-{}", std::process::id()));
    let write = || {
        let mut file = std::fs::File::create(&new)?;
        file.write_all(format!("{head}{text}").as_bytes())?;
        file.sync_all()
    };
    write()
        .and_then(|()| std::fs::rename(&new, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&new);
            failed(e)
        })
}

/// `root` as the map writes it: whole, links resolved, forward slashes.
fn place(root: &Path) -> String {
    let whole = std::fs::canonicalize(root).unwrap_or_else(|_| crate::absolute_path(root));
    let text = whole.to_string_lossy().replace('\\', "/");
    let text = match text.strip_prefix("//?/UNC/") {
        Some(share) => format!("//{share}"),
        None => text.strip_prefix("//?/").unwrap_or(&text).to_string(),
    };
    match text.trim_end_matches('/') {
        "" => text,
        trimmed => trimmed.to_string(),
    }
}

/// Whether two texts of [`place`] name one folder.
fn same_place(a: &str, b: &str) -> bool {
    match cfg!(any(windows, target_os = "macos")) {
        true => same_word(a, b),
        false => a == b,
    }
}

/// Whether `root` is a project that others may want to find.
fn is_one(root: &Path) -> bool {
    if !db_of(root).is_file() {
        return false;
    }
    let is = |folder: Option<PathBuf>| {
        folder.is_some_and(|folder| same_place(&place(&folder), &place(root)))
    };
    let here = place(root);
    let within = |folder: &Path| Path::new(&here).starts_with(place(folder));
    // `temp_dir` is a folder of the user's own on a Mac.
    let temporary = within(&std::env::temp_dir()) || (cfg!(unix) && within(Path::new("/tmp")));
    // In a second working copy (`git worktree add`), `.git` is a file that
    // names the first one's folder.
    let copy = std::fs::read_to_string(root.join(".git"))
        .is_ok_and(|text| text.replace('\\', "/").contains("/worktrees/"));
    !temporary && !copy && root.parent().is_some() && !is(crate::home_dir())
}

/// The entry of the project at `root`, from its folder and its manifest.
fn describe(root: &str) -> Project {
    let folder = Path::new(root);
    let name = folder.file_name().map_or_else(
        || root.to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let (language, package, about) = manifest(folder);
    let line = |text: String| {
        let words: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|word| !word.is_empty())
            .collect();
        let short: String = words.join(" ").chars().take(ABOUT_CHARS).collect();
        Some(short).filter(|short| !short.is_empty())
    };
    Project {
        package: package
            .and_then(line)
            .filter(|package| !package.eq_ignore_ascii_case(&name)),
        name,
        root: root.to_string(),
        language: language.map(str::to_string),
        about: about.and_then(line),
        last_seen: chrono::Utc::now().format("%Y-%m-%d").to_string(),
    }
}

/// The language, name and description that the manifest in `folder` tells.
fn manifest(folder: &Path) -> (Option<&'static str>, Option<String>, Option<String>) {
    let read = |file: &str| std::fs::read_to_string(folder.join(file)).ok();
    let table = |file: &str| read(file).map(|text| text.parse::<toml::Table>().unwrap_or_default());
    let text = |value: Option<&toml::Value>| value.and_then(|v| v.as_str()).map(str::to_string);
    if let Some(cargo) = table("Cargo.toml") {
        let package = cargo.get("package");
        let of = |field: &str| text(package.and_then(|p| p.get(field)));
        return (Some("rust"), of("name"), of("description"));
    }
    if let Some(package) = read("package.json") {
        let package: serde_json::Value = serde_json::from_str(&package).unwrap_or_default();
        let of = |field: &str| package.get(field)?.as_str().map(str::to_string);
        let typescript = folder.join("tsconfig.json").exists();
        let language = if typescript {
            "typescript"
        } else {
            "javascript"
        };
        return (Some(language), of("name"), of("description"));
    }
    if let Some(python) = table("pyproject.toml") {
        let poetry = python.get("tool").and_then(|tool| tool.get("poetry"));
        let package = python.get("project").or(poetry);
        let of = |field: &str| text(package.and_then(|p| p.get(field)));
        return (Some("python"), of("name"), of("description"));
    }
    if let Some(go) = read("go.mod") {
        let module = go.lines().find_map(|line| line.strip_prefix("module "));
        let module = module.and_then(|rest| rest.split_whitespace().next());
        // The last part can be the version: `example.com/acme/billing/v2`.
        let is_version = |part: &&str| {
            let number = part.strip_prefix('v');
            number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        let mut parts = module.unwrap_or("").trim_matches('"').rsplit('/');
        let name = parts.find(|part| !is_version(part) && !part.is_empty());
        return (Some("go"), name.map(str::to_string), None);
    }
    let has = |files: &[&str]| files.iter().any(|file| folder.join(file).exists());
    let language = if has(&["setup.py", "requirements.txt"]) {
        Some("python")
    } else if has(&["pom.xml", "build.gradle", "build.gradle.kts"]) {
        Some("java")
    } else {
        None
    };
    (language, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder for projects that isn't the temporary one: those are left out.
    struct Computer {
        home: tempfile::TempDir,
    }

    impl Computer {
        fn new() -> Self {
            let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/projects-test");
            std::fs::create_dir_all(&target).unwrap();
            let home = tempfile::tempdir_in(target).unwrap();
            Self { home }
        }

        fn map(&self) -> PathBuf {
            self.home.path().join("settings/axil/projects.toml")
        }

        fn project(&self, folder: &str, files: &[(&str, &str)]) -> PathBuf {
            let root = self.home.path().join(folder);
            std::fs::create_dir_all(root.join(".axil")).unwrap();
            std::fs::write(db_of(&root), "").unwrap();
            for (name, text) in files {
                std::fs::write(root.join(name), text).unwrap();
            }
            root
        }

        fn joined(&self, folder: &str, files: &[(&str, &str)]) -> PathBuf {
            let root = self.project(folder, files);
            assert_eq!(join_at(&self.map(), &root).unwrap(), Joined::Yes);
            root
        }

        fn load(&self) -> ProjectMap {
            ProjectMap::load_from(&self.map()).unwrap()
        }
    }

    #[test]
    fn a_project_joins_with_what_its_manifest_says() {
        let pc = Computer::new();
        pc.joined(
            "web-front",
            &[
                (
                    "package.json",
                    r#"{"name": "@acme/shop", "description": "The shop\n of  Acme"}"#,
                ),
                ("tsconfig.json", "{}"),
            ],
        );
        pc.joined(
            "Ledger",
            &[("Cargo.toml", "[package]\nname = \"ledger\"\n")],
        );
        pc.joined("plain", &[]);

        let map = pc.load();
        let names: Vec<&str> = map.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Ledger", "plain", "web-front"]);
        let web = map.find("WEB-front").unwrap();
        assert_eq!(web.package.as_deref(), Some("@acme/shop"));
        assert_eq!(web.about.as_deref(), Some("The shop of Acme"));
        assert_eq!(web.language.as_deref(), Some("typescript"));
        assert_eq!(map.find("@acme/shop").unwrap(), web);
        // The same name twice is one name.
        assert_eq!(map.find("ledger").unwrap().package, None);
    }

    #[test]
    fn joining_again_writes_only_what_is_new() {
        let pc = Computer::new();
        let root = pc.joined("api", &[]);
        let written = |pc: &Computer| std::fs::metadata(pc.map()).unwrap().modified().unwrap();
        let first = written(&pc);
        std::thread::sleep(std::time::Duration::from_millis(30));
        join_at(&pc.map(), &root).unwrap();
        assert_eq!(written(&pc), first);

        std::fs::write(
            root.join("go.mod"),
            "module example.com/acme/billing/v2 // x\n",
        )
        .unwrap();
        join_at(&pc.map(), &root).unwrap();
        let map = pc.load();
        assert_eq!(map.projects.len(), 1);
        assert_eq!(map.projects[0].package.as_deref(), Some("billing"));
    }

    #[test]
    fn a_private_project_is_not_on_the_map() {
        let pc = Computer::new();
        let root = pc.joined("client", &[]);
        pc.joined("other", &[]);
        std::fs::write(private_mark(&root), "").unwrap();
        assert_eq!(join_at(&pc.map(), &root).unwrap(), Joined::Private);
        let map = pc.load();
        assert_eq!(map.projects.len(), 1);
        // The error doesn't tell its name either.
        let error = map.find("client").unwrap_err().to_string();
        assert!(error.ends_with("There are: other"), "{error}");
    }

    #[test]
    fn temporary_folders_and_working_copies_stay_out() {
        let pc = Computer::new();
        let copy = pc.project(
            "copy",
            &[(".git", "gitdir: /home/me/api/.git/worktrees/copy\n")],
        );
        assert_eq!(join_at(&pc.map(), &copy).unwrap(), Joined::NotOne);
        let no_axil = pc.home.path().join("empty");
        std::fs::create_dir(&no_axil).unwrap();
        assert_eq!(join_at(&pc.map(), &no_axil).unwrap(), Joined::NotOne);

        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join(".axil")).unwrap();
        std::fs::write(db_of(temp.path()), "").unwrap();
        assert_eq!(join_at(&pc.map(), temp.path()).unwrap(), Joined::NotOne);
        assert!(!pc.map().exists());
    }

    #[test]
    fn one_name_for_two_projects_needs_the_folder() {
        let pc = Computer::new();
        pc.joined("acme/api", &[]);
        let second = pc.joined("other/api", &[]);
        let map = pc.load();
        let error = map.find("api").unwrap_err();
        assert!(matches!(&error, ProjectError::Several { roots, .. } if roots.len() == 2));
        let found = map.find(&second.to_string_lossy()).unwrap();
        assert!(found.root.ends_with("other/api"));

        std::fs::remove_dir_all(&second).unwrap();
        let error = map.find(&second.to_string_lossy()).unwrap_err();
        assert!(matches!(error, ProjectError::Gone { .. }), "{error}");
        // The one that is there is meant now.
        assert!(map.find("api").unwrap().root.ends_with("acme/api"));
        forget_at(&pc.map(), &found.root).unwrap();
        assert_eq!(pc.load().projects.len(), 1);
    }

    #[test]
    fn a_map_that_cannot_be_read_is_not_written_over() {
        let pc = Computer::new();
        let root = pc.joined("api", &[]);
        std::fs::write(pc.map(), "not a map").unwrap();
        assert!(join_at(&pc.map(), &root).is_err());
        assert_eq!(std::fs::read_to_string(pc.map()).unwrap(), "not a map");
    }

    #[test]
    fn projects_that_join_at_once_are_all_there() {
        let pc = Computer::new();
        let roots: Vec<PathBuf> = (0..8).map(|i| pc.project(&format!("p{i}"), &[])).collect();
        std::thread::scope(|scope| {
            for root in &roots {
                scope.spawn(|| join_at(&pc.map(), root).unwrap());
            }
        });
        assert_eq!(pc.load().projects.len(), 8);
    }

    #[test]
    fn a_prompt_speaks_of_a_project_or_not() {
        let project = |name: &str, root: &str| Project {
            name: name.into(),
            package: None,
            root: place(Path::new(root)),
            language: None,
            about: None,
            last_seen: String::new(),
        };
        let map = ProjectMap {
            projects: vec![
                project("api", "/work/acme/api"),
                project("axil", "/work/axil"),
                project("axil-atlas", "/work/axil-atlas"),
                project("ledger", "/work/ledger"),
                project("men", "/work/men"),
                project("бот", "/work/бот"),
            ],
        };
        let named = |text: &str| -> Vec<&str> {
            let found = map.named_in(text, Path::new("/work/ledger"));
            found.into_iter().map(|p| p.name.as_str()).collect()
        };
        for (text, names) in [
            ("How does axil store its vectors?", &["axil"][..]),
            ("ask Axil: where is it?", &["axil"]),
            ("does the axil atlas server need a key", &["axil-atlas"]),
            ("compare axil with axil-atlas", &["axil", "axil-atlas"]),
            ("add an api endpoint", &[]),
            ("how does the api project check tokens?", &["api"]),
            ("โปรเจกต์ api ตรวจ token ยังไง", &["api"]),
            ("take the client from `api`", &["api"]),
            ("check the api repo", &["api"]),
            ("what is in the project called api?", &["api"]),
            ("in this project the api is slow", &[]),
            ("the api project's config", &["api"]),
            ("this project's api is slow", &[]),
            ("this project is api only", &[]),
            ("a repo of api clients", &[]),
            ("the api projectId is null", &[]),
            ("pass project_id api data", &[]),
            ("open api-project.rs", &[]),
            ("the api project.toml is invalid", &[]),
            ("look into the api project.", &["api"]),
            ("fix the projectile api", &[]),
            ("check the project (api) again", &["api"]),
            ("check the (api) project", &["api"]),
            ("dans le projet : api", &["api"]),
            ("die Projektion api", &[]),
            ("APİ projesi nasıl çalışıyor?", &["api"]),
            ("这个项目的api很慢", &[]),
            ("api项目怎么验证token", &["api"]),
            ("名为api的项目", &["api"]),
            ("設定項目のapiが壊れた", &[]),
            ("このプロジェクトのapiが遅い", &[]),
            ("이 프로젝트의 api가 느려", &[]),
            ("api 프로젝트는 어떻게 해?", &["api"]),
            ("โปรเจกต์ api ตรวจ token ยังไง", &["api"]),
            ("โปรเจกเตอร์ api มีปัญหา", &[]),
            ("dự án api kiểm tra token thế nào", &["api"]),
            ("fix the report api", &[]),
            ("the projection api", &[]),
            ("im API-Projekt", &["api"]),
            ("wie macht das Axil-Projekt das?", &["axil"]),
            ("en el repositorio de api", &["api"]),
            ("no repositório da api", &["api"]),
            ("как в проекте api проверяется токен?", &["api"]),
            ("apiプロジェクトの認証は？", &["api"]),
            ("「api」の認証は？", &["api"]),
            ("“api”怎么验证token？", &["api"]),
            ("comment « api » vérifie", &["api"]),
            ("这个项目很慢。api有问题", &[]),
            ("问一下axil:怎么存", &["axil"]),
            ("What about axil...", &["axil"]),
            ("compare axil atlas with axil", &["axil-atlas", "axil"]),
            // Letters of other alphabets belong to a word too.
            ("öffne das Menü", &[]),
            ("как это работает?", &[]),
            ("спроси Бот про токены", &["бот"]),
            // Parts of paths, files, names and calls.
            ("open src/axil/mod.rs", &[]),
            ("change axil.toml", &[]),
            ("the axil_db function, axil::open and axil()", &[]),
            ("this project. api is slow", &[]),
            // The project that the session is in.
            ("what does ledger do?", &[]),
        ] {
            assert_eq!(named(text), names, "{text}");
        }
        let file = format!("look at {}/src/main.rs", map.projects[0].root);
        assert_eq!(named(&file), ["api"]);
        assert_eq!(named(&file.replace('/', "\\")), ["api"]);
        let other = format!("look at {}-v2/src/main.rs", map.projects[0].root);
        assert!(named(&other).is_empty(), "{other}");

        // A log that somebody pasted, with their own words before or after it.
        let log = "2026-12-30 12:00:01 GET /v1/bookings 200 bot ok\n".repeat(20_000);
        let started = std::time::Instant::now();
        assert_eq!(named(&format!("why does axil do this?\n{log}")), ["axil"]);
        assert_eq!(named(&format!("{log}\nwhy does axil do this?")), ["axil"]);
        let same = "axil ".repeat(200_000);
        assert_eq!(named(&same), ["axil"]);
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
