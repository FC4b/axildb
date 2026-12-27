//! `axil scip refresh` keeps the code graph to the projects that are there,
//! through the `axil` binary and with stand-ins for the external indexers.

#![cfg(feature = "cli")]
#![cfg(feature = "scip")]

use std::path::{Path, PathBuf};
use std::process::Command;

use axildb::{Axil, Direction};
use axildb::graph::AxilBuilderGraphExt;
use axildb::scip::proto::{self, symbol_role};
use prost::Message;
use serde_json::{json, Value};

const SHOW: &str = "scip-typescript npm web 1.0.0 src/`a.ts`/show().";
const FETCH: &str = "scip-python python client 1.0 client/fetch().";

struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(repo.path(".axil")).unwrap();
        repo.open();
        for indexer in ["scip-typescript", "scip-python"] {
            repo.write_indexer(indexer);
        }
        repo
    }

    fn path(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.dir.path().into(), |dir: PathBuf, part| dir.join(part))
    }

    fn open(&self) -> Axil {
        Axil::open(self.path(".axil/memory.axil"))
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap()
    }

    /// An indexer that writes to its third argument, where both of these take
    /// the output path, what [`Repo::project`] left in the project for it.
    fn write_indexer(&self, name: &str) {
        std::fs::create_dir_all(self.path("bin")).unwrap();
        #[cfg(windows)]
        std::fs::write(
            self.path(&format!("bin/{name}.cmd")),
            "@copy /y made.scip %3 >nul\r\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = self.path(&format!("bin/{name}"));
            std::fs::write(&path, "#!/bin/sh\ncp made.scip \"$3\"\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// A project in `dir` with one file that defines `symbol`.
    fn project(&self, dir: &str, marker: &str, tool: &str, file: &str, symbol: &str) {
        for path in [marker, file] {
            let path = self.path(&format!("{dir}/{path}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let index = proto::Index {
            metadata: Some(proto::Metadata {
                tool_info: Some(proto::ToolInfo {
                    name: tool.into(),
                    ..Default::default()
                }),
                project_root: format!("file://{}", self.path(dir).display()),
                ..Default::default()
            }),
            documents: vec![proto::Document {
                relative_path: file.into(),
                occurrences: vec![proto::Occurrence {
                    range: vec![1, 0, 5],
                    symbol: symbol.into(),
                    symbol_roles: symbol_role::DEFINITION,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let made = self.path(&format!("{dir}/made.scip"));
        std::fs::write(made, index.encode_to_vec()).unwrap();
    }

    fn refresh(&self, args: &[&str]) -> Value {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(self.path("bin")).chain(std::env::split_paths(&path));
        let out = Command::new(env!("CARGO_BIN_EXE_axil"))
            .current_dir(self.dir.path())
            .args(["--db", ".axil/memory.axil", "scip", "refresh"])
            .args(args)
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env("HOME", self.dir.path())
            .env("USERPROFILE", self.dir.path())
            .env("AXIL_DAEMON", "off")
            .env_remove("AXIL_DB")
            .env_remove("CLAUDE_PROJECT_DIR")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Every symbol in the graph with the file it is defined in.
    fn symbols(&self) -> Vec<(String, String)> {
        let db = self.open();
        let graph = db.graph_index_ref().unwrap();
        let mut symbols = Vec::new();
        for row in db.list("_entities").unwrap() {
            let edges = graph.edges(row.id, Some("defined_in"), Direction::Out);
            for edge in edges.unwrap() {
                let file = db.get(&edge.to).unwrap().unwrap();
                let text = |v: &Value| v.as_str().unwrap().to_string();
                symbols.push((text(&row.data["canonical_id"]), text(&file.data["path"])));
            }
        }
        symbols.sort();
        symbols
    }

    fn index_files(&self) -> Vec<String> {
        let mut files: Vec<String> = std::fs::read_dir(self.path(".axil"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| Path::new(name).extension().is_some_and(|e| e == "scip"))
            .collect();
        files.sort();
        files
    }
}

fn pair(symbol: &str, file: &str) -> (String, String) {
    (symbol.into(), file.into())
}

#[test]
fn a_refresh_removes_what_is_left_of_projects_that_are_gone() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let python = |repo: &Repo| {
        let dir = "clients/python";
        repo.project(dir, "pyproject.toml", "scip-python", "client.py", FETCH)
    };
    python(&repo);
    let result = repo.refresh(&[]);
    assert_eq!(result["refreshed"], 2, "{result}");
    assert_eq!(result.get("removed_projects"), None);
    let both = [
        pair(FETCH, "clients/python/client.py"),
        pair(SHOW, "web/src/a.ts"),
    ];
    assert_eq!(repo.symbols(), both);
    assert_eq!(repo.index_files().len(), 2);

    // An older version left a package behind that has been renamed since.
    {
        let db = repo.open();
        let symbol = "scip-typescript npm site 0.9.0 src/`a.ts`/show().";
        let entity = json!({"name": "show", "canonical_id": symbol, "source_text": "scip"});
        let entity = db.insert("_entities", entity).unwrap().id;
        let file = json!({"path": "src/a.ts", "_scip_stub": true});
        let file = db.insert("_idx_files", file).unwrap().id;
        let made = json!({"confidence": "direct", "scip_grounded": true});
        db.relate(&entity, "defined_in", &file, Some(made)).unwrap();
    }
    // As long as a project of its language was left alone, it could be that
    // one's.
    for args in [["--language", "python"], ["--dry-run", "--quiet"]] {
        let result = repo.refresh(&args);
        assert_eq!(result.get("removed_projects"), None, "{result}");
        assert_eq!(repo.symbols().len(), 3);
    }
    let result = repo.refresh(&["--language", "typescript"]);
    assert_eq!(result["removed_projects"]["sources"], json!({"unknown": 1}));
    assert_eq!(repo.symbols(), both);

    std::fs::rename(repo.path("clients"), repo.path(".parked")).unwrap();
    let result = repo.refresh(&["--dry-run"]);
    let gone = json!({"python:clients/python": 1});
    assert_eq!(result["removed_projects"]["sources"], gone);
    assert_eq!(repo.symbols(), both);
    let result = repo.refresh(&[]);
    assert_eq!(result["removed_projects"]["sources"], gone);
    assert_eq!(repo.symbols(), both[1..]);
    // Nor is there an index that would make the project look fresh, should it
    // come back.
    // The one left goes by another name now, and has no second index either.
    assert_eq!(repo.index_files(), ["index.scip"]);
    // Nor when it is asked for by its language.
    std::fs::rename(repo.path(".parked"), repo.path("clients")).unwrap();
    repo.refresh(&[]);
    assert_eq!(repo.index_files().len(), 2);
    std::fs::rename(repo.path("clients"), repo.path(".parked")).unwrap();
    let of_web = repo.index_files().pop().unwrap();
    let of_web = repo.path(".axil").join(of_web);
    let before = std::fs::read(&of_web).unwrap();
    repo.refresh(&["--language", "typescript"]);
    assert_eq!(repo.index_files(), ["index.scip"]);
    // Even if that index could not be removed, it doesn't pass for fresh, also
    // where times are too coarse to tell which of the two is newer.
    std::fs::write(&of_web, before).unwrap();
    let newer = std::fs::metadata(repo.path(".axil/index.scip")).unwrap();
    let file = std::fs::File::options().write(true).open(&of_web);
    let file = file.unwrap();
    file.set_modified(newer.modified().unwrap()).unwrap();
    drop(file);
    std::fs::rename(repo.path(".parked"), repo.path("clients")).unwrap();
    let result = repo.refresh(&["--if-stale"]);
    assert_eq!(result["refreshed"], 2, "{result}");
    assert_eq!(repo.symbols(), both);
    let files = repo.index_files();
    assert!(files.len() == 2 && !files.contains(&"index.scip".into()));
}

#[test]
fn a_project_that_is_gone_is_noticed_when_all_others_are_fresh() {
    let repo = Repo::new();
    let [_docs, tool] = ["docs", "tool"].map(|dir| {
        let symbol = format!("scip-typescript npm {dir} 1.0.0 src/`a.ts`/show().");
        repo.project(dir, "package.json", "scip-typescript", "src/a.ts", &symbol);
        pair(&symbol, &format!("{dir}/src/a.ts"))
    });
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let show = pair(SHOW, "web/src/a.ts");
    repo.refresh(&[]);
    assert_eq!(repo.symbols().len(), 3);
    let result = repo.refresh(&["--if-stale"]);
    assert_eq!(result["reason"], "fresh", "{result}");

    std::fs::remove_dir_all(repo.path("docs")).unwrap();
    let result = repo.refresh(&["--if-stale"]);
    assert_eq!(result["refreshed"], 0, "{result}");
    let gone = json!({"typescript:docs": 1});
    assert_eq!(result["removed_projects"]["sources"], gone);
    assert_eq!(repo.symbols(), [tool, show]);
    // Once: the next one has nothing to do again.
    let result = repo.refresh(&["--if-stale"]);
    assert_eq!(result["reason"], "fresh", "{result}");

    // The last ones, too.
    std::fs::remove_dir_all(repo.path("tool")).unwrap();
    std::fs::remove_dir_all(repo.path("web")).unwrap();
    repo.refresh(&["--if-stale"]);
    assert_eq!(repo.symbols(), []);
    assert!(repo.index_files().is_empty());
}

/// The single index can be of a project that is gone, from before the one that
/// is left was there.
#[test]
fn the_single_index_of_another_project_does_not_pass_for_fresh() {
    // Whichever of the two was looked at while both were there.
    for language in ["typescript", "python"] {
        let repo = Repo::new();
        let dir = "clients/python";
        repo.project(dir, "pyproject.toml", "scip-python", "client.py", FETCH);
        repo.refresh(&[]);
        assert_eq!(repo.index_files(), ["index.scip"]);
        repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
        repo.refresh(&["--language", language]);
        assert_eq!(repo.index_files().len(), 2);
        std::fs::remove_dir_all(repo.path("clients")).unwrap();
        let result = repo.refresh(&["--if-stale"]);
        assert_eq!(result["refreshed"], 1, "{language}: {result}");
        assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
        assert_eq!(repo.index_files(), ["index.scip"]);
        let result = repo.refresh(&["--if-stale"]);
        assert_eq!(result["reason"], "fresh", "{result}");
    }
}

#[test]
fn a_language_without_a_marker_keeps_its_index() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    std::fs::rename(repo.path("web/made.scip"), repo.path("made.scip")).unwrap();
    std::fs::remove_file(repo.path("web/package.json")).unwrap();
    for _ in 0..2 {
        let result = repo.refresh(&["--language", "typescript"]);
        assert_eq!(result["refreshed"], 1, "{result}");
        assert_eq!(repo.index_files(), ["index.scip"]);
        assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
    }
}

#[test]
fn an_index_with_nothing_in_it_does_not_clear_the_graph() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    repo.refresh(&[]);
    // As an earlier version left them: without their project.
    {
        let db = repo.open();
        let graph = db.graph_index_ref().unwrap();
        let mut edges = Vec::new();
        graph.for_each_edge(&mut |e| edges.push(e)).unwrap();
        for e in edges {
            graph.unrelate(&e.id).unwrap();
            let made = json!({"confidence": "direct", "scip_grounded": true});
            graph.relate(e.from, &e.edge_type, e.to, made).unwrap();
        }
    }
    let made = repo.path("web/made.scip");
    let mut index = proto::Index::decode(&*std::fs::read(&made).unwrap()).unwrap();
    index.documents.clear();
    std::fs::write(&made, index.encode_to_vec()).unwrap();
    let result = repo.refresh(&[]);
    assert_eq!(result["refreshed"], 1, "{result}");
    assert_eq!(result.get("removed_projects"), None, "{result}");
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
}
