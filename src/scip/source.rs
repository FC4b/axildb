//! Which project an index describes, as the tag its edges carry.
//!
//! An index is the whole truth about its project and says nothing about any
//! other. To replace what an earlier index of the same project left, and
//! nothing else, every edge names the project it came from.

use std::path::{Path, PathBuf};

use crate::scip::proto;

/// The directory that project paths are relative to: the one that holds
/// `.axil/`, or for a database kept elsewhere the one it is in.
pub fn project_base(db_path: &Path) -> PathBuf {
    let absolute = std::path::absolute(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let dir = absolute.parent().unwrap_or(&absolute);
    match dir.parent() {
        Some(repo) if dir.file_name().is_some_and(|name| name == ".axil") => repo.to_path_buf(),
        _ => dir.to_path_buf(),
    }
}

/// `<language>:<project directory>`, for example `rust:.` or
/// `python:clients/python`: relative to `base` if it is under it, so that
/// the tag outlives a move of the repository, and absolute otherwise.
///
/// An index that doesn't say where its project is gets
/// `<language>:file=<its own path>`. Two such indexes can't be told to be
/// about the same project, so each replaces only itself.
pub(crate) fn of_index(index: &proto::Index, scip_path: &Path, base: &Path) -> String {
    let metadata = index.metadata.as_ref();
    let tool = metadata
        .and_then(|m| m.tool_info.as_ref())
        .map(|t| t.name.as_str())
        .unwrap_or_default();
    let language = language_of_tool(tool);
    match metadata.and_then(|m| project_dir(&m.project_root)) {
        Some(dir) => {
            let found = std::fs::canonicalize(&dir).ok();
            format!("{language}:{}", place(&dir, found, base))
        }
        None => {
            let found = place_to_be(scip_path);
            format!("{language}:file={}", place(scip_path, found, base))
        }
    }
}

/// The directory of a project under the base, relative to it, from the name
/// [`of_index`] gives. `None` if the project is elsewhere or it isn't known
/// where it is.
pub(crate) fn dir_under_base(source: &str) -> Option<&str> {
    let (_, dir) = source.split_once(':')?;
    let bytes = dir.as_bytes();
    let absolute = bytes.first() == Some(&b'/') || bytes.get(1) == Some(&b':');
    (!absolute && !dir.starts_with("file=")).then_some(dir)
}

/// A document's path as the index has it, but always with `/`: not every
/// indexer writes that on Windows.
pub(crate) fn document_path(doc: &proto::Document) -> String {
    doc.relative_path.replace('\\', "/")
}

/// Give every document the path that the rest of Axil has for the file: from
/// the repository, not from the project. Two projects that both have a
/// `src/index.ts` would otherwise share its node, and neither of them would
/// reach what Axil knows about the file.
pub(crate) fn use_repository_paths(index: &mut proto::Index, source: &str) {
    let dir = dir_under_base(source).filter(|dir| *dir != ".");
    for doc in &mut index.documents {
        let path = document_path(doc);
        doc.relative_path = match dir {
            Some(dir) => format!("{dir}/{path}"),
            None => path,
        };
    }
}

/// The language of a symbol, under the name its project would have in a tag.
/// It starts with the scheme, which is as good as always the indexer's name.
pub(crate) fn language_of_symbol(symbol: &str) -> String {
    match symbol.split(' ').next().unwrap_or_default() {
        // What scip-java builds on.
        "semanticdb" => "java".into(),
        scheme => language_of_tool(scheme),
    }
}

/// The language an indexer covers, under the name `axil scip refresh` has
/// for it, so that two indexers of one language replace each other's work.
/// A tool that isn't known goes by its own name.
fn language_of_tool(tool: &str) -> String {
    match tool.to_ascii_lowercase().as_str() {
        "rust-analyzer" | "scip-rust" => "rust".into(),
        "scip-python" => "python".into(),
        "scip-typescript" => "typescript".into(),
        "scip-go" => "go".into(),
        "scip-java" => "java".into(),
        "" => "scip".into(),
        // The first `:` ends the language.
        other => other.replace(':', "-"),
    }
}

/// `project_root` as a path. Indexers write it as a `file:` URI, more or
/// less: `file:///home/me/app`, `file:///d:/app`, but also `file://d:\app`.
/// `file://server/share/app` is `\\server\share\app`.
fn project_dir(uri: &str) -> Option<PathBuf> {
    let after_scheme = uri.strip_prefix("file://");
    let rest = after_scheme.unwrap_or(uri);
    if rest.is_empty() {
        return None;
    }
    let is_path = rest.starts_with(['/', '\\', '.']) || rest.as_bytes().get(1) == Some(&b':');
    let rest = match rest.strip_prefix("localhost/") {
        Some(after_host) => format!("/{after_host}"),
        None if after_scheme.is_some() && !is_path => format!("//{rest}"),
        None => rest.to_string(),
    };
    let as_path = |text: &str| {
        let bytes = text.as_bytes();
        // `/d:/app` is a Windows path behind the slash that ends the host.
        let drive = bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':';
        if drive && bytes[1].is_ascii_alphabetic() {
            PathBuf::from(&text[1..])
        } else {
            PathBuf::from(text)
        }
    };
    // A path that isn't encoded may hold a `%41` of its own.
    let raw = as_path(&rest);
    if raw.exists() {
        return Some(raw);
    }
    Some(as_path(&percent_decoded(&rest)))
}

fn percent_decoded(text: &str) -> String {
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let pair = (bytes[at] == b'%')
            .then(|| hex(bytes.get(at + 1)).zip(hex(bytes.get(at + 2))))
            .flatten();
        match pair {
            Some((high, low)) => {
                decoded.push((high * 16 + low) as u8);
                at += 3;
            }
            None => {
                decoded.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_string())
}

/// What [`std::fs::canonicalize`] will say about `path` once there is a file.
/// The directory for it may still be missing too.
fn place_to_be(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    if let Ok(found) = std::fs::canonicalize(&path) {
        return Some(found);
    }
    path.ancestors().skip(1).find_map(|dir| {
        let missing = path.strip_prefix(dir).ok()?;
        Some(std::fs::canonicalize(dir).ok()?.join(missing))
    })
}

/// `path` with `/` separators: relative to `base` if it is under it (`.` for
/// `base` itself), else as it is.
///
/// Compared by where links lead to and in the letter case the disk has, which
/// is `found`, and just as they are if the path doesn't exist.
fn place(path: &Path, found: Option<PathBuf>, base: &Path) -> String {
    let real_base = found
        .as_ref()
        .and_then(|_| std::fs::canonicalize(base).ok());
    let path = found.as_deref().unwrap_or(path);
    match path.strip_prefix(real_base.as_deref().unwrap_or(base)) {
        Ok(inside) if inside.as_os_str().is_empty() => ".".into(),
        Ok(inside) => with_slashes(inside),
        Err(_) => with_slashes(path),
    }
}

/// A path with `/`, and without the `\\?\` that Windows puts before one it has
/// resolved.
fn with_slashes(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if let Some(share) = text.strip_prefix("//?/UNC/") {
        return format!("//{share}");
    }
    match text.strip_prefix("//?/") {
        Some(plain) => plain.to_string(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(tool: &str, project_root: &str) -> proto::Index {
        proto::Index {
            metadata: Some(proto::Metadata {
                tool_info: Some(proto::ToolInfo {
                    name: tool.into(),
                    ..Default::default()
                }),
                project_root: project_root.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_database_belongs_to_the_directory_that_holds_its_axil_dir() {
        let repo = std::env::temp_dir().join("repo");
        assert_eq!(project_base(&repo.join(".axil").join("memory.axil")), repo);
        assert_eq!(project_base(&repo.join("notes.axil")), repo);
        // A relative path is one from the current directory.
        let here = std::env::current_dir().unwrap();
        assert_eq!(project_base(Path::new(".axil/memory.axil")), here);
        assert_eq!(project_base(Path::new("notes.axil")), here);
    }

    #[test]
    fn the_same_project_gets_the_same_name_however_its_root_is_written() {
        let repo = tempfile::tempdir().unwrap();
        let project = repo.path().join("my clients").join("python");
        std::fs::create_dir_all(&project).unwrap();
        let slashes = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let (root, dir) = (slashes(repo.path()), slashes(&project));
        let lead = if root.starts_with('/') { "" } else { "/" };
        let encoded = dir.replace(' ', "%20");
        let name = |tool: &str, uri: String| {
            of_index(&index(tool, &uri), Path::new("index.scip"), repo.path())
        };
        for uri in [
            format!("file://{lead}{dir}"),
            format!("file://{lead}{encoded}"),
            format!("file://{}", project.display()),
            format!("file://localhost{lead}{encoded}"),
            dir.clone(),
            format!("{dir}/"),
        ] {
            assert_eq!(
                name("scip-python", uri.clone()),
                "python:my clients/python",
                "{uri}"
            );
        }
        // Also once the directory is gone.
        std::fs::remove_dir(&project).unwrap();
        for uri in [format!("file://{lead}{encoded}"), dir.clone()] {
            assert_eq!(name("scip-python", uri), "python:my clients/python");
        }
        for tool in ["rust-analyzer", "scip-rust"] {
            assert_eq!(name(tool, format!("file://{lead}{root}")), "rust:.");
        }
        assert_eq!(
            name("scip-ruby", format!("file://{lead}{dir}")),
            "scip-ruby:my clients/python"
        );
    }

    #[test]
    fn documents_get_their_path_from_the_repository() {
        let paths = |source: &str| {
            let mut index = proto::Index::default();
            for path in ["src/a.ts", "src\\b.ts"] {
                index.documents.push(proto::Document {
                    relative_path: path.into(),
                    ..Default::default()
                });
            }
            use_repository_paths(&mut index, source);
            index.documents.into_iter().map(|d| d.relative_path)
        };
        for (source, expected) in [
            ("typescript:.", ["src/a.ts", "src/b.ts"]),
            ("typescript:web/ui", ["web/ui/src/a.ts", "web/ui/src/b.ts"]),
            // Made elsewhere, most likely of this repository.
            ("typescript:/build/app", ["src/a.ts", "src/b.ts"]),
            ("typescript:C:/build/app", ["src/a.ts", "src/b.ts"]),
            ("scip:file=index.scip", ["src/a.ts", "src/b.ts"]),
        ] {
            assert!(paths(source).eq(expected), "{source}");
        }
    }

    /// On another computer too: `\\?\UNC\…` is not a directory called `UNC`.
    #[test]
    fn a_project_on_a_network_share_is_elsewhere() {
        for (path, shown) in [
            (r"\\?\UNC\server\share\app", "//server/share/app"),
            (r"\\server\share\app", "//server/share/app"),
            (r"\\?\D:\app", "D:/app"),
            (r"clients\python", "clients/python"),
        ] {
            assert_eq!(with_slashes(Path::new(path)), shown);
            let dir = format!("rust:{shown}");
            let is_inside = dir_under_base(&dir).is_some();
            assert_eq!(is_inside, shown.starts_with("clients"), "{path}");
        }
        let repo = tempfile::tempdir().unwrap();
        // This computer: Windows asks for the share.
        let index = index("rust-analyzer", "file://127.0.0.1/none/my%20app");
        let source = of_index(&index, Path::new("index.scip"), repo.path());
        assert_eq!(source, "rust://127.0.0.1/none/my app");
    }

    #[test]
    fn a_project_elsewhere_keeps_its_full_path() {
        let repo = tempfile::tempdir().unwrap();
        let elsewhere = of_index(
            &index("scip-java", "file:///build/agent%201/app"),
            Path::new("index.scip"),
            repo.path(),
        );
        assert_eq!(elsewhere, "java:/build/agent 1/app");
        // `repo` isn't above `repo-2`.
        let sibling = format!("{}-2", repo.path().display());
        let sibling = of_index(
            &index("scip-java", &sibling),
            Path::new("index.scip"),
            repo.path(),
        );
        assert!(sibling.ends_with("-2") && sibling.len() > 10, "{sibling}");
    }

    #[cfg(unix)]
    #[test]
    fn an_index_has_one_name_before_and_after_it_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, link) = (dir.path().join("repo"), dir.path().join("link"));
        std::fs::create_dir(&repo).unwrap();
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        for file in ["a.scip", "new/folder/a.scip"] {
            let path = link.join(file);
            let name = || of_index(&index("scip-go", ""), &path, &repo);
            assert_eq!(name(), format!("go:file={file}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            assert_eq!(name(), format!("go:file={file}"));
        }
    }

    /// The current directory is that of the package.
    #[test]
    fn an_index_named_without_a_directory_is_in_the_current_one() {
        let base = std::env::current_dir().unwrap();
        for (file, base, name) in [
            ("none.scip", base.as_path(), "none.scip"),
            ("none.scip", base.parent().unwrap(), "/none.scip"),
            ("none/a.scip", base.as_path(), "none/a.scip"),
            ("Cargo.toml", base.as_path(), "Cargo.toml"),
        ] {
            let source = of_index(&index("scip-go", ""), Path::new(file), base);
            assert!(
                source.starts_with("go:file=") && source.ends_with(name),
                "{source}"
            );
            assert!(dir_is_relative(&source), "{source}");
        }
    }

    fn dir_is_relative(source: &str) -> bool {
        let path = source.split_once("file=").unwrap().1;
        !path.starts_with('/') && !path.contains(':')
    }

    #[test]
    fn an_index_without_a_project_root_stands_for_itself() {
        let repo = tempfile::tempdir().unwrap();
        for file in ["a.scip", "b.scip"] {
            let path = repo.path().join(file);
            // Before there is a file with that name, and after.
            assert_eq!(
                of_index(&index("scip-go", ""), &path, repo.path()),
                format!("go:file={file}")
            );
            std::fs::write(&path, b"").unwrap();
            assert_eq!(
                of_index(&proto::Index::default(), &path, repo.path()),
                format!("scip:file={file}")
            );
            assert_eq!(
                of_index(&index("scip-go", ""), &path, repo.path()),
                format!("go:file={file}")
            );
        }
    }
}
