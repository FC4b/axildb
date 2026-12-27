//! Which module may use which. They were packages of their own once, and the
//! compiler refused what this test refuses: an engine that reaches into an
//! adapter, or the core into anything built on it. The program (`src/cli/`)
//! needs no rule: it is built on the library, which can't see it.

use std::fs;
use std::path::{Path, PathBuf};

/// Each module, and the other modules it may use. All may use the core, the
/// files directly in `src/`, except `atlas_proto`: the Atlas server shares it.
const MAY_USE: &[(&str, &[&str])] = &[
    // Engines.
    ("fts", &[]),
    ("graph", &[]),
    ("timeseries", &[]),
    ("vector", &[]),
    // Extensions.
    ("atlas_proto", &[]),
    ("cache", &[]),
    ("checkpoint", &[]),
    ("docs", &[]),
    ("files", &[]),
    ("indexer", &[]),
    ("judge", &[]),
    ("memory", &[]),
    ("scip", &["graph"]),
    ("sync", &["atlas_proto"]),
    ("workspace", &[]),
    // The registry of the built-in extensions.
    (
        "bundle",
        &["cache", "checkpoint", "docs", "files", "fts", "vector"],
    ),
    // Adapters.
    ("ql", &[]),
    ("runtime", &[]),
    (
        "mcp",
        &[
            "bundle",
            "cache",
            "checkpoint",
            "docs",
            "files",
            "fts",
            "graph",
            "indexer",
            "ql",
            "timeseries",
            "vector",
            "workspace",
        ],
    ),
];

fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

/// The words and signs of `source`, without comments, strings and characters.
fn tokens(source: &str) -> Vec<String> {
    let c: Vec<char> = source.chars().collect();
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let hashes = c[i + 1..].iter().take_while(|c| **c == '#').count();
        if at(i) == '/' && at(i + 1) == '/' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if at(i) == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            loop {
                match (at(i), at(i + 1)) {
                    ('/', '*') => (depth, i) = (depth + 1, i + 2),
                    ('*', '/') => (depth, i) = (depth - 1, i + 2),
                    _ => i += 1,
                }
                if depth == 0 || i >= c.len() {
                    break;
                }
            }
        } else if at(i) == 'r' && at(i + 1 + hashes) == '"' {
            i += hashes + 2;
            while i < c.len() && !(c[i] == '"' && (1..=hashes).all(|n| at(i + n) == '#')) {
                i += 1;
            }
            i += hashes + 1;
        } else if at(i) == '"' || (at(i) == '\'' && (at(i + 1) == '\\' || at(i + 2) == '\'')) {
            let end = c[i];
            i += 1;
            while i < c.len() && c[i] != end {
                i += if c[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
        } else if is_word(at(i)) {
            let word: String = c[i..].iter().take_while(|c| is_word(**c)).collect();
            i += word.chars().count();
            // `br#"…"#` is the raw string its `r` begins.
            let hashes = c[i..].iter().take_while(|c| **c == '#').count();
            if matches!(word.as_str(), "br" | "cr") && at(i + hashes) == '"' {
                i -= 1;
            } else {
                found.push(word);
            }
        } else if at(i) == ':' && at(i + 1) == ':' {
            found.push("::".into());
            i += 2;
        } else {
            if !c[i].is_whitespace() {
                found.push(c[i].into());
            }
            i += 1;
        }
    }
    found
}

/// The names `source` takes from the crate's root: `graph` in
/// `crate::graph::Edge`, both in `use crate::{graph::Edge, scip}`, and
/// `super::` as far as it reaches the root. `depth` is how far below the root
/// the file's module is: 0 for `src/lib.rs`, 2 for `src/vector/hnsw.rs`.
fn uses(source: &str, depth: usize) -> Vec<String> {
    let t = tokens(source);
    let is = |i: usize, what: &str| t.get(i).is_some_and(|t| t == what);
    let mut found = Vec::new();
    // Braces open now, and how many were where each `mod name {` and the
    // outermost `path::{` began.
    let (mut braces, mut inline, mut list) = (0, Vec::new(), None);
    for i in 0..t.len() {
        match t[i].as_str() {
            "{" => {
                if i >= 2 && is(i - 2, "mod") {
                    inline.push(braces);
                }
                if i >= 1 && is(i - 1, "::") {
                    list = list.or(Some(braces));
                }
                braces += 1;
            }
            "}" => {
                braces -= 1;
                inline.pop_if(|began| *began == braces);
                list = list.filter(|began| *began != braces);
            }
            _ => {}
        }
        // Only where a path begins, not further along it.
        if list.is_some() || (i > 0 && is(i - 1, "::")) {
            continue;
        }
        // Where the path goes on after what leads to the root, if it does.
        let mut next = i;
        let mut below = depth + inline.len();
        if is(i, "crate") && is(i + 1, "::") {
            (next, below) = (i + 2, 0);
        } else {
            if is(next, "self") && is(next + 1, "::") {
                next += 2;
            }
            while below > 0 && is(next, "super") && is(next + 1, "::") {
                (next, below) = (next + 2, below - 1);
            }
        }
        if below > 0 || !(is(next + 1, "::") || (next > i && is(next - 1, "::"))) {
            continue;
        }
        if !is(next, "{") {
            found.extend(t.get(next).cloned());
            continue;
        }
        let mut open = 0;
        for j in next..t.len() {
            match t[j].as_str() {
                "{" => open += 1,
                "}" => open -= 1,
                _ => {}
            }
            if open == 0 {
                break;
            }
            if open == 1 && (is(j, "{") || is(j, ",")) {
                found.extend(t.get(j + 1).filter(|t| *t != "}").cloned());
            }
        }
    }
    found
}

#[test]
fn it_sees_every_way_to_name_a_module() {
    let source = r##"
        use crate::{graph::{Edge, x}, scip,
          Axil};
        // crate::fts
        /* crate::fts /* nested */ crate::fts */
        const S: [&str; 3] = ["https://x", "crate::fts \" crate::fts", r#"" crate::fts"#];
        const C: [char; 3] = ['"', '\'', '{'];
        const R: &[u8] = br#"C:\"#;
        struct W(pub(crate) sync::Mutex<()>, pub(super) sync::Arc<()>);
        pub(crate) fn f<'a>() { crate :: ql::run(b"crate::fts") }
        use super::{hnsw, judge::{a, b}};
    "##;
    assert_eq!(uses(source, 2), ["graph", "scip", "Axil", "ql"]);
    let source = "use super::super::mcp; use super::cache; use super::super::{sync, docs::x};
        mod tests { use super::super::graph; use super::super::super::{fts}; } use super::super::ql;";
    assert_eq!(uses(source, 2), ["mcp", "sync", "docs", "fts", "ql"]);
    let source = "pub mod fts; use std::{path::Path, sync::{mpsc, Arc}}; use mcp::Server;
        fn f() { self::ql::run(); a::graph::b() }";
    assert_eq!(uses(source, 0), ["std", "mcp", "ql", "a"]);
}

#[test]
fn modules_use_only_what_their_tier_allows() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let is_module = |name: &str| MAY_USE.iter().any(|(m, _)| *m == name);
    let mut wrong = Vec::new();
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        let own = path.file_name().unwrap().to_string_lossy().into_owned();
        let (mut files, mut allowed) = (Vec::new(), &[][..]);
        if path.is_file() {
            files.extend(own.ends_with(".rs").then_some(path));
        } else if own != "cli" {
            let Some((_, may_use)) = MAY_USE.iter().find(|(m, _)| *m == own) else {
                panic!("src/{own}: say in MAY_USE which modules it may use");
            };
            allowed = may_use;
            rust_files(&path, &mut files);
        }
        for file in files {
            let inside = file.strip_prefix(&src).unwrap();
            let is_root = inside.ends_with("mod.rs") || inside.ends_with("lib.rs");
            let depth = inside.components().count() - usize::from(is_root);
            for used in uses(&fs::read_to_string(&file).unwrap(), depth) {
                let to_core = own == "atlas_proto" && used != own && !is_module(&used);
                let to_other = is_module(&used) && used != own && !allowed.contains(&&*used);
                if to_core || to_other {
                    let file = inside.to_string_lossy().replace('\\', "/");
                    wrong.push(format!("src/{file} uses crate::{used}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
