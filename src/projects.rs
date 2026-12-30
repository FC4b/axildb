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
}

fn known_names(known: &[String]) -> String {
    match known {
        [] => "A project gets on the map when an AI session starts in it.".into(),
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
    let settings = if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else if cfg!(target_os = "macos") {
        crate::home_dir()?.join("Library/Application Support")
    } else {
        match std::env::var_os("XDG_CONFIG_HOME").filter(|set| !set.is_empty()) {
            Some(set) => PathBuf::from(set),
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
    /// the path of its folder. Capital letters don't matter.
    pub fn find(&self, name: &str) -> Result<&Project, ProjectError> {
        let name = name.trim();
        // A package's name can hold a slash too (`@acme/shop`).
        let asked = name.contains(['/', '\\']).then(|| place(Path::new(name)));
        let is = |project: &&Project| {
            project.names().any(|own| own.eq_ignore_ascii_case(name))
                || asked
                    .as_ref()
                    .is_some_and(|asked| same_place(&project.root, asked))
        };
        let called: Vec<&Project> = self.projects.iter().filter(is).collect();
        match called[..] {
            [] => Err(ProjectError::Unknown {
                name: name.into(),
                known: self.projects.iter().map(|p| p.name.clone()).collect(),
            }),
            [project] if project.is_there() => Ok(project),
            [project] => Err(ProjectError::Gone {
                name: project.name.clone(),
                root: project.root.clone(),
            }),
            _ => Err(ProjectError::Several {
                name: name.into(),
                roots: called.iter().map(|p| p.root.clone()).collect(),
            }),
        }
    }

    /// What to give `--project` for `project`: its name, or its folder when
    /// another project has that name too.
    pub fn asked_by<'a>(&self, project: &'a Project) -> &'a str {
        match self.find(&project.name) {
            Ok(found) if same_place(&found.root, &project.root) => &project.name,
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
        let others = self
            .projects
            .iter()
            .filter(|project| !same_place(&project.root, &here));
        let slashed = text.replace('\\', "/");
        let mut found: Vec<(std::ops::Range<usize>, &Project)> = others
            .filter_map(|project| {
                let by_path = find_ignoring_case(&slashed, &project.root).next();
                let at = by_path.or_else(|| {
                    let mut names = project.names();
                    names.find_map(|name| spoken_of(text, name))
                })?;
                Some((at, project))
            })
            .collect();
        // "axil atlas" speaks of `axil-atlas`, not of `axil`.
        let spans: Vec<std::ops::Range<usize>> = found.iter().map(|(at, _)| at.clone()).collect();
        found.retain(|(at, _)| {
            let is_part = |span: &std::ops::Range<usize>| {
                span.start <= at.start && at.end <= span.end && span.len() > at.len()
            };
            !spans.iter().any(is_part)
        });
        found.sort_by_key(|(at, _)| at.start);
        found.into_iter().map(|(_, project)| project).collect()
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

/// "Project" and "repository" in the languages that prompts come in.
const PROJECT_WORDS: &str = "\
    project,repo,repository,codebase,projekt,projet,dépôt,proyecto,\
    repositorio,progetto,projeto,repositório,proje,proyek,dự án,проект,\
    репозитор,โปรเจ,โครงการ,項目,项目,專案,仓库,プロジェクト,リポジトリ,프로젝트,저장소,مشروع,\
    प्रोजेक्ट";

/// Where `text` speaks of a project called `name`.
fn spoken_of(text: &str, name: &str) -> Option<std::ops::Range<usize>> {
    if name.len() < 2 {
        return None;
    }
    // `axil-atlas` is also written "axil atlas". Both signs are one byte long,
    // so a place in the one text is the same place in the other.
    let plain = |text: &str| text.replace(['-', '_'], " ");
    let everyday = EVERYDAY
        .split(' ')
        .any(|word| word.eq_ignore_ascii_case(name));
    let found = find_ignoring_case(&plain(text), &plain(name)).find(|at| {
        let before = text[..at.start].chars().next_back();
        let mut after = text[at.end..].chars();
        let (after, then) = (after.next(), after.next());
        let joined = |c: char| c.is_ascii_alphanumeric() || "-_/\\@".contains(c);
        let part_of_more = before.is_some_and(|c| joined(c) || c == '.')
            || after.is_some_and(|c| joined(c) || c == '(')
            // `axil.toml`, `api::get`, but not the end of a sentence.
            || (matches!(after, Some('.' | ':')) && then.is_some_and(|c| !c.is_whitespace()));
        let quoted = matches!(
            (before, after),
            (Some('`'), Some('`')) | (Some('"'), Some('"')) | (Some('\''), Some('\''))
        );
        !part_of_more && (!everyday || quoted || beside_project_word(text, at))
    });
    found
}

/// Whether a word for "project" stands directly before or after `at`.
fn beside_project_word(text: &str, at: &std::ops::Range<usize>) -> bool {
    // Some languages don't put spaces between words: a little text on both
    // sides, and not the neighboring words.
    let before: String = {
        let near: Vec<char> = text[..at.start].chars().rev().take(14).collect();
        near.into_iter().rev().collect()
    };
    let after: String = text[at.end..].chars().take(14).collect();
    let near = |text: &str| {
        let text = text.to_lowercase();
        PROJECT_WORDS.split(',').any(|word| text.contains(word))
    };
    // Not over the end of a sentence.
    let before = before
        .rsplit(['.', '?', '!', '\n', ','])
        .next()
        .unwrap_or("");
    let after = after.split(['.', '?', '!', '\n', ',']).next().unwrap_or("");
    near(before) || near(after)
}

/// The places of `what` in `text`, whatever the case of their ASCII letters.
fn find_ignoring_case(text: &str, what: &str) -> std::vec::IntoIter<std::ops::Range<usize>> {
    let (text, what) = (text.to_ascii_lowercase(), what.to_ascii_lowercase());
    let found: Vec<_> = text
        .match_indices(&what)
        .map(|(start, found)| start..start + found.len())
        .collect();
    found.into_iter()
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
        change(map, |map| {
            map.projects.retain(|other| !same_place(&other.root, &root));
            map.projects.push(project.clone());
        })?;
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

/// Take the project at `root` off this user's map. It comes back when it is
/// next at work: see [`set_private`]. Returns whether it was there.
pub fn forget(root: &Path) -> Result<bool, ProjectError> {
    forget_at(&map_path().ok_or(ProjectError::Off)?, &place(root))
}

fn forget_at(map: &Path, root: &str) -> Result<bool, ProjectError> {
    let has = |map: &ProjectMap| map.projects.iter().any(|p| same_place(&p.root, root));
    if !has(&ProjectMap::load_from(map)?) {
        return Ok(false);
    }
    change(map, |map| {
        map.projects
            .retain(|project| !same_place(&project.root, root));
    })?;
    Ok(true)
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
    let until = std::time::Instant::now() + LOCK_WAIT;
    while let Err(std::fs::TryLockError::WouldBlock) = lock.try_lock() {
        if std::time::Instant::now() > until {
            return Err(unusable("another process is writing it".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut map = ProjectMap::load_from(path)?;
    change(&mut map);
    map.projects
        .sort_by_cached_key(|p| (p.name.to_lowercase(), p.root.clone()));
    let text = toml::to_string_pretty(&map).map_err(|e| unusable(e.to_string()))?;
    let head = "# The projects on this computer that use Axil. `axil projects` shows and changes them.\n\n";
    // A reader finds the old map or the new one, never a half.
    let new = path.with_extension(format!("new-{}", std::process::id()));
    std::fs::write(&new, format!("{head}{text}"))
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
    match cfg!(windows) {
        true => a.eq_ignore_ascii_case(b),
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
    let in_temp = std::env::temp_dir();
    let temporary = Path::new(&place(root)).starts_with(place(&in_temp));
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
        let name = module.and_then(|module| module.trim().rsplit('/').next());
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

        std::fs::write(root.join("go.mod"), "module example.com/acme/billing\n").unwrap();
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
        assert!(forget_at(&pc.map(), &found.root).unwrap());
        assert!(pc.load().find("api").is_ok());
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
    }
}
