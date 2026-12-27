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
    ("indexer", &[]),
    ("judge", &[]),
    ("memory", &[]),
    ("scip", &["graph"]),
    ("sync", &["atlas_proto"]),
    ("workspace", &[]),
    // The registry of the built-in extensions.
    ("bundle", &["cache", "checkpoint", "docs"]),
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

/// The names that follow `crate::` in `source`, comments left out: `graph` in
/// `crate::graph::Edge`, and both in `use crate::{graph::Edge, scip}`.
fn uses(source: &str) -> Vec<String> {
    let code: String = source
        .lines()
        .map(|line| line.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let name = |text: &str| -> String {
        text.trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    };
    let mut found = Vec::new();
    for (at, _) in code.match_indices("crate::") {
        let rest = &code[at + "crate::".len()..];
        let Some(list) = rest.strip_prefix('{') else {
            found.push(name(rest));
            continue;
        };
        let (mut depth, mut start) = (0, 0);
        for (i, c) in list.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth > 0 => depth -= 1,
                ',' | '}' if depth == 0 => {
                    found.push(name(&list[start..i]));
                    start = i + 1;
                    if c == '}' {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    found
}

#[test]
fn it_sees_every_way_to_name_a_module() {
    let source =
        "use crate::{graph::{Edge, x}, scip,\n  Axil};\n// crate::fts\nfn f() { crate::ql::run() }";
    assert_eq!(uses(source), ["graph", "scip", "Axil", "ql"]);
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
            for used in uses(&fs::read_to_string(&file).unwrap()) {
                let to_core = own == "atlas_proto" && used != own && !is_module(&used);
                let to_other = is_module(&used) && used != own && !allowed.contains(&&*used);
                if to_core || to_other {
                    let file = file
                        .strip_prefix(&src)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    wrong.push(format!("src/{file} uses crate::{used}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
