//! `axil scip refresh` keeps the code graph to the projects that are there,
//! through the `axil` binary and with stand-ins for the external indexers.

#![cfg(feature = "cli")]
#![cfg(feature = "scip")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
        self.write_script(name, "@copy /y made.scip %3 >nul", "cp made.scip \"$3\"");
    }

    /// An indexer that does what `windows` or `unix` says.
    fn write_script(&self, name: &str, windows: &str, unix: &str) {
        std::fs::create_dir_all(self.path("bin")).unwrap();
        #[cfg(windows)]
        {
            let _ = unix;
            let path = self.path(&format!("bin/{name}.cmd"));
            std::fs::write(path, format!("{windows}\r\n")).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = windows;
            let path = self.path(&format!("bin/{name}"));
            std::fs::write(&path, format!("#!/bin/sh\n{unix}\n")).unwrap();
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
        let (ok, result) = self.scip(&[&["refresh"], args].concat());
        assert!(ok, "{result}");
        result
    }

    /// Whether `axil scip` with `args` succeeded, and what it said.
    fn scip(&self, args: &[&str]) -> (bool, Value) {
        let out = self.command(args).output().unwrap();
        let result = serde_json::from_slice(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        (
            out.status.success(),
            result.unwrap_or_else(|_| json!(stderr)),
        )
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_for(".axil/memory.axil", args)
    }

    fn command_for(&self, db: &str, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(self.path("bin")).chain(std::env::split_paths(&path));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_axil"));
        cmd.current_dir(self.dir.path())
            .args(["--db", db, "scip"])
            .args(args)
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env("HOME", self.dir.path())
            .env("USERPROFILE", self.dir.path())
            .env("AXIL_DAEMON", "off")
            .env_remove("AXIL_DB")
            .env_remove("CLAUDE_PROJECT_DIR");
        cmd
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

    /// Wait until the run in the background that `spawned` tells of has its lock,
    /// and give it two seconds more to start an indexer, if it does.
    fn wait_for_start(&self, spawned: &Value) {
        let pid = spawned["pid"].to_string();
        let lock = self.path(".axil/scip-refresh.lock");
        wait_for(|| std::fs::read_to_string(&lock).is_ok_and(|text| text == pid));
        std::thread::sleep(Duration::from_secs(2));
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

/// An index that is cut off is there, but has nothing in it. It must not pass
/// for a fresh one, and a session doesn't build it again each time it starts.
#[test]
fn a_build_that_fails_leaves_no_index_and_waits_for_a_day() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let windows = "@echo half> %3\r\n@echo no memory 1>&2\r\n@exit /b 1";
    let unix = "echo half > \"$3\"\necho no memory >&2\nexit 1";
    repo.write_script("scip-typescript", windows, unix);
    let status = |repo: &Repo| repo.scip(&["status"]).1["projects"][0].clone();

    let (ok, result) = repo.scip(&["refresh", "--if-stale"]);
    assert!(!ok, "{result}");
    assert!(repo.index_files().is_empty());
    let result = repo.refresh(&["--if-stale", "--in-background"]);
    assert_eq!(result["skipped"], true, "{result}");
    let project = &result["projects"][0];
    assert_eq!(project["reason"], "failed_lately", "{result}");
    let error = project["last_error"].as_str().unwrap();
    assert!(error.contains("scip-typescript"), "{result}");
    let wait = project["retry_in_seconds"].as_u64().unwrap();
    assert!((86_000..=86_400).contains(&wait), "{result}");
    assert_eq!(status(&repo)["last_error"], error);

    // Who asks for it gets it.
    repo.write_indexer("scip-typescript");
    let result = repo.refresh(&[]);
    assert_eq!(result["refreshed"], 1, "{result}");
    assert_eq!(repo.index_files(), ["index.scip"]);
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
    assert!(status(&repo).get("last_error").is_none());
    assert_eq!(repo.refresh(&["--if-stale"])["reason"], "fresh");
    assert!(!repo.path(".axil/scip-unfinished").exists());

    // A failure takes nothing away.
    repo.write_script("scip-typescript", windows, unix);
    assert!(!repo.scip(&["refresh"]).0);
    assert_eq!(repo.index_files(), ["index.scip"]);
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
}

/// An index that doesn't say where its project is goes by its own path.
#[test]
fn an_index_without_its_project_replaces_the_one_before() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let made = repo.path("web/made.scip");
    let mut index = proto::Index::decode(&*std::fs::read(&made).unwrap()).unwrap();
    index.metadata.as_mut().unwrap().project_root.clear();
    std::fs::write(&made, index.encode_to_vec()).unwrap();
    repo.refresh(&[]);
    assert_eq!(repo.symbols(), [pair(SHOW, "src/a.ts")]);
    index.documents[0].relative_path = "src/b.ts".into();
    std::fs::write(&made, index.encode_to_vec()).unwrap();
    let result = repo.refresh(&[]);
    let source = &result["projects"][0]["ingest"]["source"];
    assert_eq!(source, "typescript:file=.axil/index.scip", "{result}");
    assert_eq!(repo.symbols(), [pair(SHOW, "src/b.ts")]);
}

#[test]
fn a_session_starts_a_build_that_goes_on_without_it() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let result = repo.refresh(&["--if-stale", "--in-background"]);
    assert_eq!(result["spawned"], true, "{result}");
    wait_for(|| !repo.path(".axil/scip-refresh.lock").exists());
    assert_eq!(repo.index_files(), ["index.scip"]);
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
}

/// However long it takes, there is one build at a time.
#[test]
fn a_build_in_the_background_is_the_only_one() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    // It goes on until it may end, and writes then, as rust-analyzer does.
    repo.write_script(
        "scip-typescript",
        "@echo start>> starts\r\n:wait\r\n@ping -n 2 127.0.0.1 >nul\r\n\
         @if not exist end goto wait\r\n@copy /y made.scip %3 >nul",
        "echo start >> starts\nwhile [ ! -e end ]; do sleep 0.1; done\ncp made.scip \"$3\"",
    );
    let background = ["--if-stale", "--in-background"];
    let lock = repo.path(".axil/scip-refresh.lock");
    let result = repo.refresh(&background);
    assert_eq!(result["spawned"], true, "{result}");
    wait_for(|| repo.path("web/starts").exists());
    // As if it had started ten minutes ago.
    let file = std::fs::File::options().write(true).open(&lock).unwrap();
    let past = std::time::SystemTime::now() - Duration::from_secs(600);
    file.set_modified(past).unwrap();
    drop(file);
    let again = repo.refresh(&background);
    // One that was started before, and comes to it only now.
    let late = repo.refresh(&["--if-stale", "--holds-lock"]);
    std::fs::write(repo.path("web/end"), "").unwrap();
    for other in [again, late] {
        assert_eq!(other["reason"], "already_running", "{other}");
        assert_eq!(other["lock_pid"], result["pid"], "{other}");
    }

    wait_for(|| !lock.exists());
    assert_eq!(repo.refresh(&background)["reason"], "fresh");
    assert_eq!(repo.index_files(), ["index.scip"]);
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
    let starts = std::fs::read_to_string(repo.path("web/starts")).unwrap();
    assert_eq!(starts.lines().count(), 1, "{starts}");
}

/// An indexer takes gigabytes. With a session in each of some projects, all of
/// them would start one at once.
#[test]
fn builds_of_several_projects_take_turns() {
    for first_args in [&["refresh", "--in-background"][..], &["refresh"]] {
        let (first, second) = (Repo::new(), Repo::new());
        for repo in [&first, &second] {
            repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
        }
        first.write_script(
            "scip-typescript",
            "@echo start>> starts\r\n:wait\r\n@ping -n 2 127.0.0.1 >nul\r\n\
             @if not exist end goto wait\r\n@copy /y made.scip %3 >nul",
            "echo start >> starts\nwhile [ ! -e end ]; do sleep 0.1; done\ncp made.scip \"$3\"",
        );
        second.write_script(
            "scip-typescript",
            "@echo start>> starts\r\n@copy /y made.scip %3 >nul",
            "echo start >> starts\ncp made.scip \"$3\"",
        );
        // Both are of the same user.
        let of_second = |args: &[&str]| {
            let mut run = second.command(&[&["refresh"], args].concat());
            let home = first.dir.path();
            let out = run.env("HOME", home).env("USERPROFILE", home).output();
            serde_json::from_slice::<Value>(&out.unwrap().stdout).unwrap()
        };
        // So that the first one ends when this test fails, too.
        let end = Ends(first.path("web/end"));
        let mut run = first.command(first_args).stdout(Stdio::null()).spawn();
        wait_for(|| first.path("web/starts").exists());
        // Someone waits for a build by hand, so it doesn't wait itself.
        assert_eq!(of_second(&[])["refreshed"], 1);
        let (index, starts) = (second.path(".axil/index.scip"), second.path("web/starts"));
        for made in [&index, &starts] {
            std::fs::remove_file(made).unwrap();
        }

        second.wait_for_start(&of_second(&["--in-background"]));
        assert!(!starts.exists(), "it didn't wait for {first_args:?}");
        drop(end);
        for repo in [&first, &second] {
            wait_for(|| !repo.path(".axil/scip-refresh.lock").exists());
            assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
        }
        assert!(index.exists() && starts.exists());
        assert!(run.as_mut().unwrap().wait().unwrap().success());
    }
}

/// The file that lets a stand-in for an indexer end, written when this goes.
struct Ends(PathBuf);

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "");
    }
}

/// A build in the background has waited for its turn. The project it finds then
/// isn't the one it was started for.
#[test]
fn a_build_that_waited_looks_at_the_project_again() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let turn = std::fs::File::create(repo.path(".axil/indexer.lock")).unwrap();
    turn.lock().unwrap();
    repo.wait_for_start(&repo.refresh(&["--in-background"]));
    // Another branch, which has a second project.
    repo.project(
        "client",
        "pyproject.toml",
        "scip-python",
        "client.py",
        FETCH,
    );
    drop(turn);
    wait_for(|| !repo.path(".axil/scip-refresh.lock").exists());
    assert_eq!(
        repo.symbols(),
        [pair(FETCH, "client/client.py"), pair(SHOW, "web/src/a.ts")]
    );
    assert_eq!(repo.refresh(&["--if-stale"])["reason"], "fresh");
}

/// A build that was killed left its lock. Someone builds by hand, and a session
/// starts meanwhile: the lock is that of the build by hand then.
#[test]
fn a_run_by_hand_takes_a_lock_that_is_left_over() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let lock = repo.path(".axil/scip-refresh.lock");
    let file = std::fs::File::create(&lock).unwrap();
    let past = std::time::SystemTime::now() - Duration::from_secs(600);
    file.set_modified(past).unwrap();
    drop(file);
    assert_eq!(repo.refresh(&[])["refreshed"], 1);
    assert!(!lock.exists());
}

/// From another directory, with a path that is relative to that one.
#[test]
fn a_build_in_the_background_finds_the_database() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let mut run = repo.command_for("../.axil/memory.axil", &["refresh", "--in-background"]);
    assert!(run
        .current_dir(repo.path("web"))
        .status()
        .unwrap()
        .success());
    wait_for(|| !repo.path(".axil/scip-refresh.lock").exists());
    assert_eq!(repo.index_files(), ["index.scip"]);
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
}

/// `axil --db notes.axil`: a path that names no directory, and one that isn't
/// `.axil`. The projects are the ones beside it, not those a level higher.
#[test]
fn a_build_in_the_background_looks_where_it_was_started() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let mut run = repo.command_for("notes.axil", &["refresh", "--in-background"]);
    let web = repo.path("web");
    std::fs::create_dir(repo.path("api")).unwrap();
    std::fs::write(repo.path("api/pyproject.toml"), "").unwrap();
    let out = run.current_dir(&web).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    wait_for(|| !web.join("scip-refresh.lock").exists());
    let log = std::fs::read_to_string(web.join("scip-refresh.log")).unwrap_or_default();
    // With the Python project it would be one of two, and named after it.
    assert!(web.join("index.scip").exists(), "{log}");
}

/// The next session tries it, whatever has become of other runs.
#[test]
fn only_a_real_build_of_the_own_project_puts_it_off() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("package.json"), "").unwrap();
    let other = other.path().to_str().unwrap();
    let last_error = || repo.scip(&["status"]).1["projects"][0]["last_error"].clone();
    let fails = |word: &str| {
        let (windows, unix) = (format!("@exit /b {word}"), format!("exit {word}"));
        repo.write_script("scip-typescript", &windows, &unix);
    };

    fails("3");
    assert!(!repo.scip(&["refresh", "--dry-run"]).0);
    assert!(!repo.scip(&["refresh", "--root", other]).0);
    assert!(!repo.scip(&["refresh", "--language", "python"]).0);
    assert_eq!(last_error(), Value::Null);
    assert!(!repo.path(".axil/scip-unfinished").exists());

    // Nor do they take away why it waits.
    assert!(!repo.scip(&["refresh"]).0);
    let error = last_error();
    assert!(error.as_str().unwrap().contains('3'), "{error}");
    fails("4");
    assert!(!repo.scip(&["refresh", "--dry-run"]).0);
    assert!(!repo.scip(&["refresh", "--root", other]).0);
    assert_eq!(last_error(), error);
    // `axil reindex` names the repository itself.
    let own = repo.dir.path().to_str().unwrap();
    let result = repo.refresh(&["--if-stale", "--root", own]);
    assert_eq!(result["projects"][0]["reason"], "failed_lately", "{result}");
    assert!(!repo.scip(&["refresh", "--root", own]).0);
    assert!(last_error().as_str().unwrap().contains('4'));
}

/// Nothing is in the graph after a dry run, so nothing is fresh.
#[test]
fn a_dry_run_leaves_everything_as_it_was() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let result = repo.refresh(&["--dry-run"]);
    assert_eq!(
        result["projects"][0]["ingest"]["applied"], false,
        "{result}"
    );
    assert!(repo.index_files().is_empty() && repo.symbols().is_empty());
    let result = repo.refresh(&["--if-stale"]);
    assert_eq!(result["refreshed"], 1, "{result}");
    assert_eq!(repo.symbols(), [pair(SHOW, "web/src/a.ts")]);
}

/// Where the user wants the index, there is the index and nothing else.
#[test]
fn an_index_that_goes_elsewhere_leaves_nothing_beside_it() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let elsewhere = repo.path("elsewhere");
    let place = elsewhere.join("my.scip");
    let to_place = ["refresh", "--output", place.to_str().unwrap()];
    repo.write_script("scip-typescript", "@exit /b 1", "exit 1");
    assert!(!repo.scip(&to_place).0);
    assert!(!elsewhere.exists());
    // Nor is the project's own index put off.
    repo.write_indexer("scip-typescript");
    assert_eq!(repo.refresh(&["--if-stale"])["refreshed"], 1);
    assert!(repo.scip(&to_place).0);
    let files: Vec<_> = std::fs::read_dir(&elsewhere).unwrap().collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(place.exists() && !repo.path(".axil/scip-unfinished").exists());
}

#[test]
fn a_run_by_hand_leaves_the_lock_of_another() {
    let repo = Repo::new();
    repo.project("web", "package.json", "scip-typescript", "src/a.ts", SHOW);
    let lock = repo.path(".axil/scip-refresh.lock");
    std::fs::write(&lock, "1").unwrap();
    assert_eq!(repo.refresh(&[])["refreshed"], 1);
    assert_eq!(std::fs::read(&lock).unwrap(), b"1");
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(repo.refresh(&[])["refreshed"], 1);
    assert!(!lock.exists());
}

fn wait_for(is_so: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !is_so() {
        assert!(Instant::now() < until, "it takes too long");
        std::thread::sleep(Duration::from_millis(50));
    }
}
