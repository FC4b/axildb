//! Project scanner — walks a directory tree and detects project type.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ignore::{WalkBuilder, WalkState};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::IndexConfig;

/// Detected project type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectType {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Java,
    CSharp,
    Unknown,
}

impl ProjectType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Java => "java",
            Self::CSharp => "csharp",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for ProjectType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Information about a scanned project.
#[derive(Debug, Clone)]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub project_type: ProjectType,
    pub name: String,
}

/// A source file discovered during scanning.
#[derive(Debug, Clone)]
pub struct ScannedFile {
    /// Absolute path.
    pub path: PathBuf,
    /// Path relative to project root.
    pub rel_path: String,
    /// Detected language for this file.
    pub language: Language,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Last modified time.
    pub modified: Option<SystemTime>,
}

/// Language of a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Java,
    CSharp,
    Markdown,
    Toml,
    Yaml,
    Json,
    Other,
}

impl Language {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Java => "java",
            Self::CSharp => "csharp",
            Self::Markdown => "markdown",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::Json => "json",
            Self::Other => "other",
        }
    }

    /// Whether this language has a dedicated parser.
    pub fn has_parser(&self) -> bool {
        matches!(
            self,
            Self::Rust | Self::TypeScript | Self::JavaScript | Self::Python
        )
    }

    pub fn from_extension(ext: &str) -> Self {
        match ext {
            "rs" => Self::Rust,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "py" | "pyi" => Self::Python,
            "go" => Self::Go,
            "java" => Self::Java,
            "cs" => Self::CSharp,
            "md" | "mdx" => Self::Markdown,
            "toml" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "json" => Self::Json,
            _ => Self::Other,
        }
    }
}

/// Directories with installed packages or compiled files, whatever is in them.
/// Hidden ones (`.git`, `.venv`, `.next`) need no entry: the walk skips them
/// all.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "bower_components",
    "site-packages",
    "__pycache__",
];

/// Directories that tools fill, but whose names projects also use for code of
/// their own: skipped only with a sign that a tool filled this one. `dist` has
/// a rule of its own, [`is_delivered`].
const GENERATED_DIRS: &[GeneratedDir] = &[
    GeneratedDir {
        names: &["target"],
        inside: &["CACHEDIR.TAG"], // written by cargo
        beside: &["pom.xml"],
    },
    GeneratedDir {
        names: &["build"],
        inside: &["CMakeCache.txt"],
        beside: &["build.gradle", "build.gradle.kts"],
    },
    GeneratedDir {
        names: &["vendor"],
        inside: &["modules.txt", "autoload.php"],
        beside: &[],
    },
    GeneratedDir {
        names: &["venv", "env", "virtualenv"],
        inside: &["pyvenv.cfg"],
        beside: &[],
    },
    GeneratedDir {
        names: &["coverage"],
        inside: &["lcov-report", "lcov.info"],
        beside: &[],
    },
];

/// One entry of [`GENERATED_DIRS`]: a directory with one of `names` that has
/// one of `inside` in it or one of `beside` next to it.
struct GeneratedDir {
    names: &'static [&'static str],
    inside: &'static [&'static str],
    beside: &'static [&'static str],
}

/// Whether `dir` holds what a tool put there and not the project's own code.
fn is_foreign_dir(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // On Windows and macOS, `Build` is where a tool finds its `build`.
    let is_one_of = |names: &[&str]| names.iter().any(|one| one.eq_ignore_ascii_case(name));
    let has = |dir: &Path, files: &[&str]| files.iter().any(|file| dir.join(file).exists());
    let parent = dir.parent();
    is_one_of(SKIP_DIRS)
        || is_one_of(&["dist"]) && parent.is_some_and(is_delivered)
        || GENERATED_DIRS.iter().any(|generated| {
            is_one_of(generated.names)
                && (has(dir, generated.inside)
                    || parent.is_some_and(|parent| has(parent, generated.beside)))
        })
}

/// Whether the `package.json` in `package` names its `dist` as what the
/// package delivers. A `package.json` alone is no sign: projects in other
/// languages have one for their tools.
fn is_delivered(package: &Path) -> bool {
    let text = std::fs::read_to_string(package.join("package.json")).unwrap_or_default();
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    fn names_dist(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(path) => {
                path.trim_start_matches("./").split('/').next() == Some("dist")
            }
            serde_json::Value::Array(all) => all.iter().any(names_dist),
            serde_json::Value::Object(all) => all.values().any(names_dist),
            _ => false,
        }
    }
    [
        "main", "module", "browser", "types", "typings", "exports", "bin", "files",
    ]
    .iter()
    .any(|field| manifest.get(field).is_some_and(names_dist))
}

/// File extensions for binary/generated files to skip.
const SKIP_EXTENSIONS: &[&str] = &[
    "exe", "dll", "so", "dylib", "o", "a", "lib", "png", "jpg", "jpeg", "gif", "bmp", "ico", "svg",
    "webp", "mp3", "mp4", "wav", "avi", "mov", "zip", "tar", "gz", "bz2", "xz", "7z", "rar",
    "wasm", "pyc", "pyo", "class", "lock", // lockfiles are not useful for understanding
    "map",  // source maps
];

/// Endings of code that a tool made short: nobody reads or edits it.
const MINIFIED: &[&str] = &[".min.js", ".min.mjs", ".min.cjs"];

/// Detect the primary project type from marker files.
pub fn detect_project_type(root: &Path) -> ProjectType {
    if root.join("Cargo.toml").exists() {
        ProjectType::Rust
    } else if root.join("tsconfig.json").exists() {
        ProjectType::TypeScript
    } else if root.join("package.json").exists() {
        ProjectType::JavaScript
    } else if root.join("pyproject.toml").exists()
        || root.join("setup.py").exists()
        || root.join("requirements.txt").exists()
    {
        ProjectType::Python
    } else if root.join("go.mod").exists() {
        ProjectType::Go
    } else if root.join("pom.xml").exists() || root.join("build.gradle").exists() {
        ProjectType::Java
    } else if has_extension_in_dir(root, "csproj") {
        ProjectType::CSharp
    } else {
        ProjectType::Unknown
    }
}

fn has_extension_in_dir(dir: &Path, ext: &str) -> bool {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|e| e == ext) {
                return true;
            }
        }
    }
    false
}

/// Detect the project name from the root directory or manifest files.
pub fn detect_project_name(root: &Path, project_type: ProjectType) -> String {
    match project_type {
        ProjectType::Rust => {
            if let Ok(contents) = std::fs::read_to_string(root.join("Cargo.toml")) {
                if let Ok(parsed) = contents.parse::<toml::Table>() {
                    // Workspace name or package name
                    if let Some(pkg) = parsed.get("package") {
                        if let Some(name) = pkg.get("name").and_then(|v| v.as_str()) {
                            return name.to_string();
                        }
                    }
                    if let Some(ws) = parsed.get("workspace") {
                        if let Some(pkg) = ws.get("package") {
                            if let Some(name) = pkg.get("name").and_then(|v| v.as_str()) {
                                return name.to_string();
                            }
                        }
                    }
                }
            }
        }
        ProjectType::TypeScript | ProjectType::JavaScript => {
            if let Ok(contents) = std::fs::read_to_string(root.join("package.json")) {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&contents) {
                    if let Some(name) = parsed.get("name").and_then(|v| v.as_str()) {
                        return name.to_string();
                    }
                }
            }
        }
        ProjectType::Python => {
            if let Ok(contents) = std::fs::read_to_string(root.join("pyproject.toml")) {
                if let Ok(parsed) = contents.parse::<toml::Table>() {
                    if let Some(proj) = parsed.get("project") {
                        if let Some(name) = proj.get("name").and_then(|v| v.as_str()) {
                            return name.to_string();
                        }
                    }
                }
            }
        }
        ProjectType::Go => {
            if let Ok(contents) = std::fs::read_to_string(root.join("go.mod")) {
                if let Some(line) = contents.lines().next() {
                    if let Some(module) = line.strip_prefix("module ") {
                        let parts: Vec<&str> = module.trim().rsplit('/').collect();
                        if let Some(name) = parts.first() {
                            return name.to_string();
                        }
                    }
                }
            }
        }
        _ => {}
    }

    // Fallback: directory name
    root.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string()
}

/// A source file [`scan_files`] left out for exceeding `max_file_size_kb`.
/// Serializes as `{"path", "size_bytes"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedFile {
    /// Path relative to the scan root, with `/` separators.
    #[serde(rename = "path")]
    pub rel_path: String,
    /// File size in bytes.
    pub size_bytes: u64,
}

/// What [`scan_files`] found under a project root.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    /// Files to index, sorted by relative path.
    pub files: Vec<ScannedFile>,
    /// Source files left out for size, largest first. Their symbols are
    /// missing from code-search and fts and nothing else says why, so a
    /// caller that indexes should report them: see [`skipped_large_warning`].
    pub skipped_large: Vec<SkippedFile>,
}

/// The one-line warning for files a scan left out for size, or `None` when
/// it left out none. Names the three largest.
pub fn skipped_large_warning(skipped: &[SkippedFile], max_file_size_kb: u64) -> Option<String> {
    if skipped.is_empty() {
        return None;
    }
    let shown: Vec<String> = skipped
        .iter()
        .take(3)
        .map(|f| format!("{} ({} KB)", f.rel_path, f.size_bytes / 1024))
        .collect();
    let more = skipped.len().saturating_sub(3);
    let more_note = if more > 0 { format!(", +{more} more") } else { String::new() };
    Some(format!(
        "[axil-index] skipped {} file(s) over max_file_size_kb = {} KB: {}{} — their symbols will NOT be searchable; raise [index].max_file_size_kb in axil.toml to include them",
        skipped.len(),
        max_file_size_kb,
        shown.join(", "),
        more_note,
    ))
}

/// A database's own files: its core file and every companion Axil derives
/// from its path ([`crate::is_database_file_name`]). `memory.axil.ts`
/// would otherwise read as TypeScript.
struct DatabaseFiles {
    /// The directory holding the database, canonicalized.
    dir: PathBuf,
    /// The core file's name.
    name: String,
}

impl DatabaseFiles {
    fn new(db_path: &Path) -> Option<Self> {
        let name = db_path.file_name()?.to_string_lossy().into_owned();
        let parent = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = std::fs::canonicalize(parent).ok()?;
        Some(Self { dir, name })
    }

    fn contains(&self, path: &Path) -> bool {
        let Some(name) = path.file_name() else {
            return false;
        };
        // Only an entry named like the database pays for a canonicalize.
        crate::is_database_file_name(&self.name, &name.to_string_lossy())
            && path
                .parent()
                .and_then(|p| std::fs::canonicalize(p).ok())
                .is_some_and(|dir| dir == self.dir)
    }
}

/// Scan a project directory for source files.
///
/// Respects `.gitignore` (also in a project that isn't a git repository) and
/// `.axilignore`. Skips binary files, minified ones, and directories with
/// installed packages or build output ([`SKIP_DIRS`], [`GENERATED_DIRS`]).
/// Given the database the scan is for, also skips that database's own files,
/// wherever in the tree it lives.
///
/// Files over `max_file_size_kb` are not indexed and not printed about: they
/// come back in [`Scan::skipped_large`], so a read path that only checks
/// freshness stays quiet while an index run can warn.
pub fn scan_files(root: &Path, config: &IndexConfig, db_path: Option<&Path>) -> Scan {
    scan(root, config, db_path, None)
}

/// [`scan_files`], for the files named in `wanted` only (paths relative to
/// `root`, with forward slashes). Lists each of them exactly when the whole
/// scan would, and reads no directory that leads to none of them.
pub fn scan_these_files(
    root: &Path,
    config: &IndexConfig,
    db_path: Option<&Path>,
    wanted: &HashSet<String>,
) -> Scan {
    scan(root, config, db_path, Some(wanted))
}

/// `path` relative to `root`, with forward slashes: Windows' own spelling
/// (`src\main.rs`) would make the index non-portable across OSes and break
/// the `/tests/` skip patterns.
fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// For work on many files at once. The other half is for what else runs.
pub(super) fn half_of_the_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2))
}

fn scan(
    root: &Path,
    config: &IndexConfig,
    db_path: Option<&Path>,
    wanted: Option<&HashSet<String>>,
) -> Scan {
    let skip_exts: HashSet<&str> = SKIP_EXTENSIONS.iter().copied().collect();
    let max_size = config.max_file_size_kb.saturating_mul(1024);

    // Build additional ignore patterns from config
    let extra_ignores: Vec<&str> = config.ignore.iter().map(|s| s.as_str()).collect();

    let mut walker = WalkBuilder::new(root);
    walker
        .hidden(true) // skip hidden files/dirs
        .git_ignore(true) // respect .gitignore
        // Also in a downloaded archive, or before the first `git init`.
        .require_git(false)
        .git_global(false)
        .git_exclude(true)
        // The index root is the ignore boundary. Without this, a project
        // nested inside another repo inherits that repo's .gitignore — e.g. a
        // checkout under a workspace whose .gitignore has `models/` silently
        // loses every `**/models/` subtree (Django's db/models vanished this
        // way). The project's own .gitignore/.axilignore still apply.
        .parents(false);

    // Respect .axilignore files (same syntax as .gitignore)
    walker.add_custom_ignore_filename(".axilignore");

    let db_files = db_path.and_then(DatabaseFiles::new);
    // The wanted files and the directories on the way to them. The walk keeps
    // its filter, so the filter needs its own copy.
    let leads_to_wanted: Option<HashSet<String>> = wanted.map(|wanted| {
        wanted
            .iter()
            .flat_map(|path| Path::new(path).ancestors())
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect()
    });
    let base = root.to_path_buf();
    walker.filter_entry(move |entry| {
        leads_to_wanted
            .as_ref()
            .is_none_or(|paths| paths.contains(&relative(entry.path(), &base)))
            && !db_files
                .as_ref()
                .is_some_and(|files| files.contains(entry.path()))
            // The project itself may be a directory called `dist`.
            && !(entry.depth() > 0
                && entry.file_type().is_some_and(|kind| kind.is_dir())
                && is_foreign_dir(entry.path()))
    });

    let files = Mutex::new(Vec::new());
    let skipped_large: Mutex<Vec<SkippedFile>> = Mutex::default();

    let look_at = |entry: ignore::DirEntry| {
        let path = entry.path();

        // The walk knows it of all but links. To ask the disk for every file took
        // longer than the walk itself.
        let is_dir = match entry.file_type() {
            Some(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => path.is_dir(),
        };
        if is_dir {
            return;
        }

        let rel = relative(path, root);
        // On the way to a wanted file, but not one itself: `a.rs` where
        // `a.rs/b` or, on Windows, `.\\a.rs` was asked for.
        if wanted.is_some_and(|wanted| !wanted.contains(&rel)) {
            return;
        }

        // Skip files matching extra ignore patterns.
        if extra_ignores.iter().any(|pat| {
            // Simple glob: "*.pb.rs" or "generated/"
            if let Some(suffix) = pat.strip_prefix('*') {
                rel.ends_with(suffix)
            } else if pat.ends_with('/') {
                rel.starts_with(pat.trim_end_matches('/'))
            } else {
                rel.starts_with(pat) || rel.contains(pat)
            }
        }) {
            return;
        }

        // Skip by extension
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let minified = |rel: &str| MINIFIED.iter().any(|ending| rel.ends_with(ending));
        if skip_exts.contains(ext) || minified(&rel.to_ascii_lowercase()) {
            return;
        }

        // Detect language
        let language = Language::from_extension(ext);

        // Skip non-source files in "auto" mode
        if config.languages.contains(&"auto".to_string()) {
            if matches!(language, Language::Other) {
                return;
            }
        } else {
            // Only index configured languages
            let lang_str = language.as_str();
            if !config.languages.iter().any(|l| l == lang_str) {
                return;
            }
        }

        // Skip test files if configured
        if !config.index_tests {
            let lower = rel.to_lowercase();
            if lower.contains("/tests/")
                || lower.contains("/test/")
                || lower.contains("_test.")
                || lower.ends_with("_test.rs")
                || lower.ends_with("_test.py")
                || lower.contains(".test.")
                || lower.contains(".spec.")
            {
                return;
            }
        }

        // Check file size
        let metadata = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(_) => return,
        };
        let size = metadata.len();
        if size > max_size {
            // A silently missing file poisons recall: queries for its symbols
            // return nothing and nothing says why. Record it for the caller.
            skipped_large.lock().push(SkippedFile {
                rel_path: rel,
                size_bytes: size,
            });
            return;
        }

        let modified = metadata.modified().ok();

        files.lock().push(ScannedFile {
            path: path.to_path_buf(),
            rel_path: rel,
            language,
            size_bytes: size,
            modified,
        });
    };
    // For a few files more threads would only cost their start.
    walker.threads(match wanted {
        Some(_) => 1,
        None => half_of_the_threads(),
    });
    walker.build_parallel().run(|| {
        Box::new(|entry| {
            entry.into_iter().for_each(&look_at);
            WalkState::Continue
        })
    });

    let (mut files, mut skipped_large) = (files.into_inner(), skipped_large.into_inner());
    skipped_large.sort_by(|a, b| {
        let by_size = b.size_bytes.cmp(&a.size_bytes);
        by_size.then_with(|| a.rel_path.cmp(&b.rel_path))
    });

    // Sort by path for deterministic output
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Scan {
        files,
        skipped_large,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_detection() {
        assert_eq!(Language::from_extension("rs"), Language::Rust);
        assert_eq!(Language::from_extension("ts"), Language::TypeScript);
        assert_eq!(Language::from_extension("tsx"), Language::TypeScript);
        assert_eq!(Language::from_extension("mts"), Language::TypeScript);
        assert_eq!(Language::from_extension("cts"), Language::TypeScript);
        assert_eq!(Language::from_extension("py"), Language::Python);
        assert_eq!(Language::from_extension("go"), Language::Go);
        assert_eq!(Language::from_extension("xyz"), Language::Other);
    }

    #[test]
    fn project_type_display() {
        assert_eq!(ProjectType::Rust.as_str(), "rust");
        assert_eq!(ProjectType::TypeScript.as_str(), "typescript");
    }

    /// The walk has several threads, which come to the folders in any order.
    #[test]
    fn files_come_in_the_order_of_their_paths() {
        let dir = tempfile::tempdir().unwrap();
        let mut expected = Vec::new();
        for folder in 0..40 {
            let folder = format!("m{folder}/inner");
            std::fs::create_dir_all(dir.path().join(&folder)).unwrap();
            for file in ["a.rs", "b.py", "large.rs"] {
                let size = if file == "large.rs" { 3000 } else { 3 };
                let path = format!("{folder}/{file}");
                std::fs::write(dir.path().join(&path), "x".repeat(size)).unwrap();
                expected.push(path);
            }
        }
        expected.sort();
        let (large, small): (Vec<_>, Vec<_>) =
            expected.iter().partition(|path| path.ends_with("large.rs"));
        let config = IndexConfig {
            max_file_size_kb: 2,
            ..Default::default()
        };
        let scan = scan_files(dir.path(), &config, None);
        let paths: Vec<_> = scan.files.iter().map(|file| &file.rel_path).collect();
        assert_eq!(paths, small);
        let paths: Vec<_> = scan
            .skipped_large
            .iter()
            .map(|file| &file.rel_path)
            .collect();
        assert_eq!(paths, large);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_listed_and_one_to_a_directory_isnt_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (root, other) = (dir.path().join("project"), dir.path().join("other"));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("b.rs"), "fn b() {}").unwrap();
        std::os::unix::fs::symlink(other.join("b.rs"), root.join("a.rs")).unwrap();
        std::os::unix::fs::symlink(&other, root.join("more.rs")).unwrap();
        let scan = scan_files(&root, &IndexConfig::default(), None);
        let paths: Vec<_> = scan
            .files
            .iter()
            .map(|file| (&*file.rel_path, file.size_bytes))
            .collect();
        assert_eq!(paths, [("a.rs", 9)]);
    }

    #[test]
    fn scan_ignores_parent_repo_gitignore() {
        // A project nested inside another git repo must not inherit that
        // repo's ignore rules: only ignore files at or below the index root
        // apply. The parent here ignores `models/`, which would otherwise
        // swallow the project's `models/` source directory.
        let parent = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(parent.path().join(".git")).unwrap();
        std::fs::write(parent.path().join(".gitignore"), "models/\n").unwrap();

        let proj = parent.path().join("proj");
        std::fs::create_dir_all(proj.join("models")).unwrap();
        std::fs::write(proj.join("models").join("a.py"), "def f():\n    pass\n").unwrap();
        std::fs::write(proj.join("b.py"), "def g():\n    pass\n").unwrap();

        let config = IndexConfig::default();
        let files = scan_files(&proj, &config, None).files;
        let rels: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(rels.contains(&"models/a.py"), "parent .gitignore leaked: {rels:?}");
        assert!(rels.contains(&"b.py"), "{rels:?}");

        // The project's OWN .gitignore still applies.
        std::fs::write(proj.join(".gitignore"), "models/\n").unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let files = scan_files(&proj, &config, None).files;
        let rels: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(!rels.contains(&"models/a.py"), "own .gitignore ignored: {rels:?}");
        assert!(rels.contains(&"b.py"), "{rels:?}");
    }

    #[test]
    fn a_gitignore_counts_without_a_git_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("made/deep")).unwrap();
        std::fs::write(root.join(".gitignore"), "made/\n").unwrap();
        std::fs::write(root.join("made/deep/a.py"), "x = 1\n").unwrap();
        std::fs::write(root.join("b.py"), "x = 1\n").unwrap();
        assert_eq!(rels(root), ["b.py"]);
    }

    /// The paths that a scan of `root` with the usual settings lists.
    fn rels(root: &Path) -> Vec<String> {
        let files = scan_files(root, &IndexConfig::default(), None).files;
        files.into_iter().map(|file| file.rel_path).collect()
    }

    #[test]
    fn code_of_others_and_build_output_are_left_out() {
        // The project's directory itself has one of the names.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("dist");
        let write = |rel: &str, text: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("../package.json", r#"{"main": "dist/web/admin.js"}"#);
        write(
            "web/package.json",
            r#"{"exports": {".": {"import": "./dist/made.js"}}}"#,
        );
        write(
            "tools/package.json",
            r#"{"main": "distance.js", "scripts": {"send": "python dist/send.py"}}"#,
        );

        let foreign = [
            "node_modules/lib/index.js",
            "web/node_modules/lib/index.js",
            "tools/Lib/site-packages/lib.py",
            "rust/target/debug/build/made.rs",
            "java/target/Made.java",
            "web/dist/made.js",
            "native/Build/made.rs",
            "gradle/build/Made.java",
            "go/vendor/lib/lib.go",
            "venv/bin/activate_this.py",
            "web/coverage/sorter.js",
            "web/lib.min.js",
            "web/Other.Min.js",
        ];
        // The same names without a sign of a tool are the project's own.
        let own = [
            "code/build/steps.py",
            "code/coverage/report.py",
            "code/dist/send.py",
            "code/env/read.py",
            "code/target/aim.py",
            "code/vendor/shop.py",
            "python/dist/send.py",
            "python/setup.py",
            "tools/dist/send.py",
            "web/admin.js",
        ];
        foreign
            .iter()
            .chain(&own)
            .for_each(|rel| write(rel, "x = 1\n"));
        for sign in [
            "rust/target/CACHEDIR.TAG",
            "java/pom.xml",
            "native/Build/CMakeCache.txt",
            "gradle/build.gradle",
            "go/vendor/modules.txt",
            "venv/pyvenv.cfg",
            "web/coverage/lcov.info",
        ] {
            write(sign, "");
        }
        let listed = rels(&root);
        let code: Vec<&String> = listed
            .iter()
            .filter(|rel| !rel.ends_with(".json"))
            .collect();
        assert_eq!(code, own.iter().collect::<Vec<_>>());
    }

    #[test]
    fn scan_respects_config() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("main.rs"), "fn main() {}").unwrap();
        std::fs::write(src.join("big.rs"), "x".repeat(200_000)).unwrap(); // > 100KB

        // Pin the cap explicitly: this tests that the config is respected,
        // not what the shipped default happens to be.
        let mut config = IndexConfig::default();
        config.max_file_size_kb = 100;
        let scan = scan_files(dir.path(), &config, None);

        assert_eq!(scan.files.len(), 1); // big.rs should be skipped
        assert_eq!(scan.files[0].rel_path, "src/main.rs");
        assert_eq!(
            scan.skipped_large,
            [SkippedFile {
                rel_path: "src/big.rs".into(),
                size_bytes: 200_000,
            }]
        );
        let warning = skipped_large_warning(&scan.skipped_large, 100).unwrap();
        assert!(
            warning.starts_with("[axil-index] skipped 1 file(s) over max_file_size_kb = 100 KB: src/big.rs (195 KB)"),
            "{warning}"
        );
        assert_eq!(skipped_large_warning(&[], 100), None);
    }

    #[test]
    fn scan_skips_the_database_and_its_companions() {
        // A database kept in the tree, not under a hidden `.axil/`. Its
        // timeseries companion ends in `.ts`, so by extension it is
        // TypeScript; small enough here that only the exclusion keeps it out.
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("memory.axil.fts")).unwrap();
        let db = data.join("memory.axil");
        std::fs::write(&db, "").unwrap();
        std::fs::write(data.join("memory.axil.ts"), "export const x = 1;\n").unwrap();
        std::fs::write(data.join("memory.axil.vec.code"), "").unwrap();
        std::fs::write(data.join("memory.axil.fts/notes.py"), "x = 1\n").unwrap();
        // Named like the database but not one of its files: still source.
        std::fs::write(data.join("memory.axilx.ts"), "export const y = 2;\n").unwrap();
        std::fs::write(data.join("memory.axil.helpers.ts"), "export const z = 3;\n").unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn f() {}\n").unwrap();
        let config = IndexConfig::default();

        let rels = |db_path: Option<&Path>| -> Vec<String> {
            scan_files(dir.path(), &config, db_path)
                .files
                .into_iter()
                .map(|f| f.rel_path)
                .collect()
        };
        let sources = [
            "data/memory.axil.helpers.ts",
            "data/memory.axilx.ts",
            "lib.rs",
        ];
        assert_eq!(rels(Some(&db)), sources);
        // Found by its canonical location, however the path was spelled.
        let spelled = dir.path().join("data/../data/memory.axil");
        assert_eq!(rels(Some(&spelled)), sources);
        assert!(rels(None).contains(&"data/memory.axil.ts".to_string()));
    }

    #[test]
    fn a_scan_for_some_files_finds_what_the_whole_scan_does_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let write = |rel: &str, text: &str| {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(".axilignore", "left_out.rs\n");
        write("src/.axilignore", "deep/hidden.rs\n");
        for rel in [
            "lib.rs",
            "left_out.rs",
            "src/a.rs",
            "src/deep/b.rs",
            "src/deep/hidden.rs",
            "src/big.rs",
            "generated/c.rs",
            "node_modules/lib/d.js",
            "vendor/lib/e.go",
            "vendor/modules.txt",
            "data/memory.axil.ts",
            "picture.png",
        ] {
            write(rel, if rel == "src/big.rs" { "xxxx" } else { "x" });
        }
        std::fs::write(dir.path().join("src/big.rs"), "x".repeat(3000)).unwrap();
        let mut config = IndexConfig::default();
        config.max_file_size_kb = 2;
        config.ignore = vec!["generated/".into()];
        let db = dir.path().join("data/memory.axil");
        let rels = |scan: Scan| -> Vec<String> {
            scan.files.into_iter().map(|f| f.rel_path).collect()
        };
        let whole = rels(scan_files(dir.path(), &config, Some(&db)));
        assert_eq!(whole, ["lib.rs", "src/a.rs", "src/deep/b.rs"]);

        // One at a time, for every file there and some that are not.
        for asked in [
            "lib.rs",
            "left_out.rs",
            "src/a.rs",
            "src/deep/b.rs",
            "src/deep/hidden.rs",
            "src/big.rs",
            "generated/c.rs",
            "node_modules/lib/d.js",
            "vendor/lib/e.go",
            "data/memory.axil.ts",
            "picture.png",
            "src/gone.rs",
            "src",
            "",
            "../lib.rs",
            "src\\a.rs",
            "src/a.rs/child",
            "./lib.rs",
        ] {
            let wanted = HashSet::from([asked.to_string()]);
            let found = rels(scan_these_files(dir.path(), &config, Some(&db), &wanted));
            let expected: Vec<String> = whole.iter().filter(|p| *p == asked).cloned().collect();
            assert_eq!(found, expected, "{asked:?}");
        }
        let two = HashSet::from(["src/deep/b.rs".to_string(), "lib.rs".to_string()]);
        let found = rels(scan_these_files(dir.path(), &config, Some(&db), &two));
        assert_eq!(found, ["lib.rs", "src/deep/b.rs"]);
        let none = scan_these_files(dir.path(), &config, None, &HashSet::new());
        assert!(none.files.is_empty());
    }
}
