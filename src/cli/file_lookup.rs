//! Which indexed file a path on the command line means.
//!
//! The index stores paths from the directory that holds `.axil/`. People,
//! agents and editors give them from there, from the directory they work in,
//! as absolute paths, or shortened to an end that is long enough to tell.

use std::path::{Component, Path, PathBuf};

use axildb::Record;
use serde_json::Value;

use crate::cli_io;

/// The rows of `file` among those of the indexed files: by its path from the
/// directory that holds `.axil/`, then by the one from the working directory,
/// and if there is no such file, by the only path that ends with it.
///
/// One file can have two rows, the indexer's and one that SCIP made without
/// knowing of it, with the symbols on either. The indexer's comes first.
pub fn indexed_file<'r>(
    rows: &'r [Record],
    db_path: &Path,
    here: Option<&Path>,
    file: &str,
) -> Vec<&'r Record> {
    let path_of = |row: &Record| {
        // Older versions stored it as Windows has it.
        let path = row.data.get("path").and_then(Value::as_str);
        path.map(with_slashes)
    };
    let paths: Vec<String> = rows.iter().filter_map(path_of).collect();
    let Some(path) = find(&paths, db_path, here, file) else {
        return Vec::new();
    };
    let mut found: Vec<&Record> = rows
        .iter()
        .filter(|row| path_of(row).is_some_and(|other| same(&other, path)))
        .collect();
    found.sort_by_key(|row| row.data.get("_scip_stub") == Some(&Value::Bool(true)));
    found
}

/// Which of `paths` is that of `file`, given by someone who works in `here`.
fn find<'p>(
    paths: &'p [String],
    db_path: &Path,
    here: Option<&Path>,
    file: &str,
) -> Option<&'p String> {
    let db_path = absolute(db_path);
    let mut base = db_path.parent()?;
    if base.file_name().is_some_and(|name| name == ".axil") {
        base = base.parent()?;
    }
    let indexed = |names: &[String]| {
        let mut names = names.iter();
        names.find_map(|name| paths.iter().find(|path| same(path, name)))
    };

    let file = with_slashes(file);
    // Windows has some that are neither absolute nor relative: `\src\lib.rs`
    // is on the current drive, `D:lib.rs` in the current directory of `D:`.
    let is_relative = !Path::new(&file).has_root()
        && !matches!(
            Path::new(&file).components().next(),
            Some(Component::Prefix(_))
        );
    if !is_relative {
        return indexed(&paths_from(base, Path::new(&file)));
    }
    let mut parts = file.split('/').filter(|part| !matches!(*part, "" | "."));
    // From the root that is next to the repository, or back in it if a
    // directory in there has the name of the repository.
    let goes_up = parts.next() == Some("..");
    let here = here.map(absolute);
    let dirs = [Some(base).filter(|_| !goes_up), here.as_deref()];
    for dir in dirs.into_iter().flatten() {
        let file = dir.join(&file);
        let found = indexed(&paths_from(base, &file));
        // If it is there, it is the very file, only not indexed.
        if found.is_some() || file.exists() {
            return found;
        }
    }
    // Of several files with that ending none is a good guess: half of a Rust
    // project is called `mod.rs`.
    let ending = format!("/{}", without_dots(&file)?);
    let mut ends_with_it = paths.iter().filter(|path| {
        let start = path.len().checked_sub(ending.len());
        start.is_some_and(|start| path.get(start..).is_some_and(|end| same(end, &ending)))
    });
    let found = ends_with_it.next()?;
    ends_with_it
        .all(|other| same(other, found))
        .then_some(found)
}

/// The path of `file` from `base`, both absolute: as it is written, in the
/// directory it is really in, and as the file is really called, as there can
/// be links on the way. None of them if it is not in there.
fn paths_from(base: &Path, file: &Path) -> Vec<String> {
    let real_base = resolve(base);
    // What `..` leads back to depends on whether it follows a link.
    let goes_back = file.components().any(|c| c == Component::ParentDir);
    let as_written = (!goes_back).then(|| absolute(file));
    // A link to a file is indexed under its own name.
    let in_real_dir = file.parent().zip(file.file_name());
    let in_real_dir = in_real_dir.map(|(dir, name)| resolve(dir).join(name));
    let names = [
        as_written.and_then(|file| under(base, &file)),
        in_real_dir.and_then(|file| under(&real_base, &file)),
        under(&real_base, &resolve(file)),
    ];
    names.into_iter().flatten().collect()
}

/// The rest of `file` after `base`, by their text alone.
fn under(base: &Path, file: &Path) -> Option<String> {
    let [base, file] = [base, file].map(|path| with_slashes(&path.to_string_lossy()));
    let base = format!("{}/", base.trim_end_matches('/'));
    let start = file.get(..base.len())?;
    same(start, &base).then(|| file[base.len()..].to_string())
}

/// `path` without any link in it, as far as it exists.
fn resolve(path: &Path) -> PathBuf {
    // Windows does away with `..` before it looks at the disk.
    let path = match cfg!(windows) {
        true => absolute(path),
        false => path.to_path_buf(),
    };
    let mut real = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => drop(real.pop()),
            // The root too: a drive can stand for a directory of another.
            Component::RootDir | Component::Normal(_) => {
                real.push(part);
                real = real.canonicalize().unwrap_or(real);
            }
            _ => real.push(part),
        }
    }
    absolute(&real)
}

/// `path` as an absolute one with neither `.` nor `..`, by its text alone.
fn absolute(path: &Path) -> PathBuf {
    // Windows doesn't take `/` or `..` in a path that starts with `\\?\`.
    axildb::absolute_path(Path::new(&with_slashes(&path.to_string_lossy())))
}

/// A relative path without `.` and doubled slashes. None if it has a `..`,
/// which says where it starts, so that it is not the end of another.
fn without_dots(path: &str) -> Option<String> {
    let parts = path.split('/').filter(|part| !matches!(*part, "" | "."));
    let parts: Vec<&str> = parts.collect();
    (!parts.is_empty() && !parts.contains(&"..")).then(|| parts.join("/"))
}

/// Whether two paths are the same: Windows doesn't tell `A` from `a`.
fn same(a: &str, b: &str) -> bool {
    a == b || cfg!(windows) && a.eq_ignore_ascii_case(b)
}

/// A path with `/` only, and without the `\\?\` Windows puts before some.
fn with_slashes(path: &str) -> String {
    // On Unix it may be part of a name, but not of one in the index.
    let path = path.replace('\\', "/");
    if let Some(share) = path.strip_prefix("//?/UNC/") {
        return format!("//{share}");
    }
    match path.strip_prefix("//?/") {
        Some(path) => path.to_string(),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEXED: [&str; 7] = [
        "src/lib.rs",
        "src/api/mod.rs",
        "src/user/mod.rs",
        "admin/src/page.rs",
        "web/src/page.rs",
        "admin/src/draft.rs",
        "tools/gen.rs",
    ];

    struct Repo {
        _dir: tempfile::TempDir,
        root: PathBuf,
        db: PathBuf,
        here: PathBuf,
    }

    impl Repo {
        /// A repository with these files on disk, whether indexed or not.
        fn with(on_disk: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("repo");
            for file in on_disk {
                let file = root.join(file);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "").unwrap();
            }
            Repo {
                db: root.join(".axil/memory.axil"),
                here: root.clone(),
                root,
                _dir: dir,
            }
        }

        fn working_in(mut self, dir: &str) -> Self {
            self.here = self.root.join(dir);
            std::fs::create_dir_all(&self.here).unwrap();
            self
        }

        fn find(&self, file: &str) -> Option<String> {
            let paths = INDEXED.map(String::from);
            find(&paths, &self.db, Some(&self.here), file).cloned()
        }

        #[track_caller]
        fn assert_finds(&self, expected: Option<&str>, spellings: &[&str]) {
            for file in spellings {
                assert_eq!(self.find(file).as_deref(), expected, "{file}");
            }
        }
    }

    #[test]
    fn a_path_from_the_root_in_any_spelling() {
        let repo = Repo::with(&["src/lib.rs"]);
        let spellings = [
            "src/lib.rs",
            "./src/lib.rs",
            "src//lib.rs",
            "src/./lib.rs",
            "src/api/../lib.rs",
            "gone/../src/lib.rs",
            "src\\lib.rs",
            "lib.rs",
        ];
        repo.assert_finds(Some("src/lib.rs"), &spellings);
        repo.assert_finds(None, &["", ".", "src", "ib.rs", "lib", "../src/lib.rs"]);
        repo.assert_finds(None, &["x/../lib.rs", "src/..", "src/lib.rs/.."]);
        // Not on disk makes no difference.
        repo.assert_finds(Some("src/api/mod.rs"), &["src/api/mod.rs", "api//mod.rs"]);
        repo.assert_finds(None, &["mod.rs", "src/page.rs"]);
        if cfg!(windows) {
            repo.assert_finds(Some("src/lib.rs"), &["SRC\\Lib.rs", "LIB.RS"]);
        }
    }

    #[test]
    fn an_absolute_path_is_never_another_files() {
        let repo = Repo::with(&["src/lib.rs"]);
        let at = |file: &str| repo.root.join(file).to_str().unwrap().to_string();
        repo.assert_finds(Some("src/lib.rs"), &[&at("src/lib.rs")]);
        repo.assert_finds(Some("web/src/page.rs"), &[&at("web/src/page.rs")]);
        // About to be made. `tools/gen.rs` is the only one with this ending.
        repo.assert_finds(None, &[&at("gen.rs"), &at(""), "/gen.rs", "\\gen.rs"]);
        if cfg!(windows) {
            repo.assert_finds(None, &["Q:gen.rs", "Q:src/../gen.rs", "Q:/gen.rs"]);
        }
        // What the system calls it.
        let real = repo.root.canonicalize().unwrap().join("src");
        let real = real.join("lib.rs");
        repo.assert_finds(Some("src/lib.rs"), &[real.to_str().unwrap()]);
    }

    #[test]
    fn a_path_from_the_working_directory() {
        let repo = Repo::with(&["web/src/draft.rs"]).working_in("web");
        repo.assert_finds(Some("web/src/page.rs"), &["src/page.rs", "./src/page.rs"]);
        repo.assert_finds(Some("admin/src/page.rs"), &["../admin/src/page.rs"]);
        // From the root still, as Axil prints them.
        repo.assert_finds(Some("src/lib.rs"), &["src/lib.rs"]);
        // `web` has its own draft, which is not indexed.
        repo.assert_finds(None, &["src/draft.rs"]);
        let elsewhere = Repo::with(&[]).working_in("docs");
        elsewhere.assert_finds(Some("admin/src/draft.rs"), &["src/draft.rs"]);
        elsewhere.assert_finds(None, &["src/page.rs"]);
    }

    /// A file next to the repository is not one in it, nor a reason to stop.
    #[test]
    fn a_path_that_leaves_the_repository() {
        let repo = Repo::with(&["../admin/src/page.rs"]).working_in("web");
        repo.assert_finds(Some("admin/src/page.rs"), &["../admin/src/page.rs"]);
        // A directory with the name of the repository, whose own `src/lib.rs`
        // is not the one meant.
        let repo = Repo::with(&["src/lib.rs", "repo/src/lib.rs"]).working_in("web");
        repo.assert_finds(None, &["../repo/src/lib.rs"]);
        // Whoever works next to it means the file there, if there is one.
        let repo = Repo::with(&["../gen.rs"]).working_in("..");
        repo.assert_finds(None, &["gen.rs", "./gen.rs"]);
        repo.assert_finds(Some("admin/src/draft.rs"), &["draft.rs"]);
    }

    /// The database and the working directory can come with the prefix, from
    /// whatever asked the system for them.
    #[cfg(windows)]
    #[test]
    fn verbatim_paths() {
        let mut repo = Repo::with(&["src/lib.rs", "gen.rs"]);
        let root = repo.root.canonicalize().unwrap();
        assert!(root.to_str().unwrap().starts_with("\\\\?\\"));
        repo.db = root.join(".axil").join("memory.axil");
        repo.here = root;
        repo.assert_finds(
            Some("src/lib.rs"),
            &["src/lib.rs", "tools\\..\\src\\lib.rs"],
        );
        repo.assert_finds(None, &["gen.rs"]);
        assert_eq!(
            with_slashes(r"\\?\UNC\host\share\a.rs"),
            "//host/share/a.rs"
        );
        assert_eq!(with_slashes(r"\\?\C:\a.rs"), "C:/a.rs");
    }

    #[cfg(unix)]
    #[test]
    fn links() {
        use std::os::unix::fs::symlink;
        let mut repo = Repo::with(&["src/lib.rs", "src/api/mod.rs", "api/x.rs"]);
        // The repository by another name, with files that are not on disk.
        let name = repo.root.parent().unwrap().join("name");
        symlink(&repo.root, &name).unwrap();
        repo.db = name.join(".axil/memory.axil");
        repo.here = repo.root.join("web");
        repo.assert_finds(Some("web/src/page.rs"), &["src/page.rs"]);
        repo.assert_finds(Some("admin/src/page.rs"), &["../admin/src/page.rs"]);
        let absolute = repo.root.join("web/src/page.rs");
        repo.assert_finds(Some("web/src/page.rs"), &[absolute.to_str().unwrap()]);
        // A link to a directory that is indexed under its own name.
        symlink(repo.root.join("src/api"), repo.root.join("link")).unwrap();
        repo.assert_finds(Some("src/api/mod.rs"), &["link/mod.rs"]);
        // `..` after a link leads to where the link points.
        let spellings = ["link/../lib.rs", "gone/../link/../lib.rs"];
        repo.assert_finds(Some("src/lib.rs"), &spellings);
        // Also out of the repository.
        let outside = repo.root.parent().unwrap().join("outside");
        std::fs::create_dir_all(outside.join("dir")).unwrap();
        std::fs::create_dir_all(outside.join("src")).unwrap();
        std::fs::write(outside.join("src/lib.rs"), "").unwrap();
        std::fs::write(outside.join("gen.rs"), "").unwrap();
        symlink(outside.join("dir"), repo.root.join("out")).unwrap();
        let absolute = repo.root.join("out/../src/lib.rs");
        repo.assert_finds(None, &[absolute.to_str().unwrap()]);
        repo.here = repo.root.clone();
        repo.assert_finds(Some("tools/gen.rs"), &["gen.rs"]);
        repo.assert_finds(None, &["out/../src/lib.rs", "out/../gen.rs"]);
        // The working directory is not asked, as this one is there.
        std::fs::create_dir_all(repo.root.join("web")).unwrap();
        std::fs::write(outside.join("src/page.rs"), "").unwrap();
        repo.here = repo.root.join("web");
        repo.assert_finds(None, &["out/../src/page.rs"]);
        // The same for what is gone from the disk.
        std::fs::remove_file(outside.join("src/lib.rs")).unwrap();
        std::fs::remove_file(repo.root.join("src/lib.rs")).unwrap();
        repo.assert_finds(None, &[absolute.to_str().unwrap(), "out/../src/lib.rs"]);
        repo.assert_finds(Some("src/lib.rs"), &["link/../lib.rs"]);
        // A link to a file has a name of its own.
        std::fs::create_dir_all(repo.root.join("tools")).unwrap();
        symlink(outside.join("gen.rs"), repo.root.join("tools/gen.rs")).unwrap();
        repo.assert_finds(Some("tools/gen.rs"), &["tools/gen.rs", "../tools/gen.rs"]);
        // Also where the root goes by its other name.
        repo.here = repo.root.join("tools");
        repo.assert_finds(Some("tools/gen.rs"), &["gen.rs", "./gen.rs"]);
        // Out of the repository and further up.
        std::fs::create_dir_all(outside.join("a/b")).unwrap();
        std::fs::write(outside.join("src/lib.rs"), "").unwrap();
        symlink(outside.join("a/b"), repo.root.join("deep")).unwrap();
        repo.here = repo.root.join("web");
        repo.assert_finds(None, &["deep/../../src/lib.rs"]);
    }
}
