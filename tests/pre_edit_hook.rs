//! What an agent is told before it edits a file, through `axil hook run`: what
//! is remembered about the very function it is going to change comes first.

#![cfg(feature = "cli")]
#![cfg(feature = "scip")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use axildb::Axil;
use axildb::graph::AxilBuilderGraphExt;
use axildb::scip::proto::{self, symbol_role};
use prost::Message;
use serde_json::{json, Value};

const AUTH: &str = "\
pub struct Session {
    user: String,
}

impl Session {
    /// Whether it is over.
    pub fn is_expired(&self) -> bool {
        self.age() > LIMIT
    }

    pub fn renew_token(&mut self) {
        self.token = new();
    }
}

fn check_login(name: &str) -> bool {
    let user = find(name);
    user.is_some()
}
";

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    /// A project with `src/auth.rs`, its index, and these decisions. They are
    /// stored one after the other, so the last one is the newest.
    fn new(decisions: &[&str]) -> Self {
        let project = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let root = project.dir.path();
        std::fs::create_dir_all(root.join(".axil")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/auth.rs"), AUTH).unwrap();
        // The hook has nothing to start: this session has had its boot.
        std::fs::write(root.join("axil-session-s1.booted"), "").unwrap();
        drop(
            Axil::open(project.db())
                .with_graph_engine()
                .unwrap()
                .build()
                .unwrap(),
        );
        for summary in decisions {
            let data = json!({ "summary": summary }).to_string();
            project.axil(&["store", "decisions", &data]);
        }
        let symbols = [
            "Session#",
            "impl#[Session]is_expired().",
            "impl#[Session]renew_token().",
            "check_login().",
        ];
        let occurrences = (0..).step_by(10).zip(symbols).map(|(line, name)| {
            let range = vec![line, 4, 10];
            proto::Occurrence {
                range,
                symbol: format!("rust-analyzer cargo app 0.1.0 auth/{name}"),
                symbol_roles: symbol_role::DEFINITION,
                enclosing_range: vec![line, 0, line + 5, 0],
                ..Default::default()
            }
        });
        let index = proto::Index {
            documents: vec![proto::Document {
                language: "Rust".into(),
                relative_path: "src/auth.rs".into(),
                occurrences: occurrences.collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let scip = root.join("index.scip");
        std::fs::write(&scip, index.encode_to_vec()).unwrap();
        project.axil(&["ingest-scip", scip.to_str().unwrap()]);
        project
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join(".axil").join("memory.axil")
    }

    fn command(&self) -> Command {
        let home: &Path = self.dir.path();
        let mut command = Command::new(env!("CARGO_BIN_EXE_axil"));
        command.current_dir(home).env("AXIL_DAEMON", "off");
        for name in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
            command.env(name, home);
        }
        command
            .env_remove("AXIL_DB")
            .env_remove("CLAUDE_PROJECT_DIR");
        command
    }

    fn axil(&self, args: &[&str]) -> Value {
        let mut command = self.command();
        let out = command.arg("--db").arg(self.db()).args(args).output();
        let out = out.unwrap();
        assert!(out.status.success(), "axil {args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    /// What the hook says before `tool_input` is applied to `src/auth.rs`.
    fn before(&self, tool: &str, mut tool_input: Value) -> String {
        let file = self.dir.path().join("src/auth.rs");
        tool_input["file_path"] = json!(file.to_str().unwrap());
        let event = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s1",
            "cwd": self.dir.path().to_str().unwrap(),
            "tool_name": tool,
            "tool_input": tool_input,
        });
        let mut hook = self
            .command()
            .args(["hook", "run", "--dialect", "claude"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = hook.stdin.take().unwrap();
        stdin.write_all(event.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = hook.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        if out.stdout.is_empty() {
            return String::new();
        }
        let said: Value = serde_json::from_slice(&out.stdout).unwrap();
        let said = &said["hookSpecificOutput"]["additionalContext"];
        said.as_str().unwrap().to_string()
    }

    fn before_replacing(&self, old: &str, new: &str) -> String {
        assert!(AUTH.contains(old));
        self.before("Edit", json!({"old_string": old, "new_string": new}))
    }
}

/// The lines about memories, without their ids.
fn memories(said: &str) -> Vec<&str> {
    let lines = said.lines().filter_map(|line| line.strip_prefix("  • "));
    lines
        .map(|line| line.split(" (id=").next().unwrap())
        .collect()
}

#[test]
fn memories_about_the_function_come_first() {
    let p = Project::new(&[
        "`check_login` must not block",
        "Everything in src/auth.rs is public",
        "`Session::is_expired` counts in seconds",
        "`check_login` takes a name, not an id",
        "All of src/auth.rs is tested",
        "`renew_token` runs once an hour",
    ]);
    let said = p.before_replacing("find(name)", "look_up(name)");
    assert!(said.contains("past memories about src/auth.rs"), "{said}");
    let known = memories(&said);
    assert_eq!(
        known[..2],
        [
            "[decisions about check_login] `check_login` takes a name, not an id",
            "[decisions about check_login] `check_login` must not block",
        ]
    );
    // Then the file's own, as before; three in all.
    assert_eq!(known.len(), 3, "{said}");
    assert!(known[2].contains("src/auth.rs"), "{said}");

    // The same function again: it has been said.
    assert_eq!(p.before_replacing("user.is_some()", "true"), "");
    // Another one: only what is known about that one.
    let said = p.before_replacing("self.age() > LIMIT", "false");
    assert!(said.contains("about what you are changing in src/auth.rs"));
    assert_eq!(
        memories(&said),
        ["[decisions about Session::is_expired] `Session::is_expired` counts in seconds"]
    );
}

#[test]
fn an_edit_of_no_function_is_about_the_file() {
    let decisions = ["`check_login` must not block", "src/auth.rs is public"];
    let p = Project::new(&decisions);
    let said = p.before("Write", json!({"content": "// Gone"}));
    let known = [
        "[decisions] src/auth.rs is public",
        "[decisions] `check_login` must not block",
    ];
    assert_eq!(memories(&said), known);
    // What has been said once isn't said again about the function.
    assert_eq!(p.before_replacing("find(name)", "look_up(name)"), "");
}

#[test]
fn a_memory_that_only_mentions_the_function_is_left_out() {
    let status = format!(
        "Status: {} and `check_login` too",
        "much was done ".repeat(20)
    );
    let p = Project::new(&[
        &status,
        "The my_check_login_page `check_login_page` is slow",
    ]);
    let look = |symbol: &str| {
        let lookup = ["recall-for-file", "src/auth.rs", "--only-symbols"];
        p.axil(&[&lookup[..], &["--symbol", symbol]].concat())
    };
    assert_eq!(look("check_login")["matches"], 0);
    p.axil(&["store", "errors", r#"{"error": "check_login() hung"}"#]);
    p.axil(&["maintain", "--if-stale"]);
    let found = look("check_login");
    assert_eq!(found["matches"], 1, "{found}");
    assert_eq!(found["results"][0]["symbol"], "check_login");
    assert_eq!(found["results"][0]["match"], "symbol");
    // Not one of this file's.
    assert_eq!(look("check_logout")["matches"], 0);
}

/// From inside `Session::renew_token` to inside `check_login`.
const TWO_FUNCTIONS: &str = "\
        self.token = new();
    }
}

fn check_login(name: &str) -> bool {
    let user = find(name);";

const RENEWED: &str = "`renew_token` runs once an hour";

const ABOUT_LOGIN: [&str; 3] = [
    "`check_login` must not block",
    "`check_login` takes a name, not an id",
    "`check_login` is tried three times",
];

fn are_about_login(said: &str) -> bool {
    let known = memories(said);
    known.len() == 3 && known.iter().all(|line| line.contains("about check_login"))
}

#[test]
fn a_file_that_found_no_room_has_its_turn_later() {
    let p = Project::new(&[&["src/auth.rs is public"][..], &ABOUT_LOGIN].concat());
    let said = p.before_replacing("find(name)", "look_up(name)");
    assert!(are_about_login(&said), "{said}");
    let said = p.before_replacing("find(name)", "look_up(name)");
    assert_eq!(memories(&said), ["[decisions] src/auth.rs is public"]);
    assert_eq!(p.before_replacing("find(name)", "look_up(name)"), "");
}

#[test]
fn a_function_that_found_no_room_has_its_turn_later() {
    let of_file = [
        "src/auth.rs is old",
        "src/auth.rs is new",
        "src/auth.rs is public",
    ];
    let p = Project::new(&[&of_file[..], &[RENEWED], &ABOUT_LOGIN].concat());
    let said = p.before("Write", json!({"content": "// Gone"}));
    assert!(memories(&said)
        .iter()
        .all(|line| line.contains("src/auth.rs")));
    let said = p.before_replacing(TWO_FUNCTIONS, "");
    assert!(are_about_login(&said), "{said}");
    let said = p.before_replacing("self.token = new();", "");
    let renewed = format!("[decisions about Session::renew_token] {RENEWED}");
    assert_eq!(memories(&said), [renewed]);
    assert_eq!(p.before_replacing("self.token = new();", ""), "");
}

/// What the hook has noted as looked up.
fn looked_up(p: &Project) -> usize {
    let files = std::fs::read_dir(p.dir.path()).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    names.filter(|name| name.contains(".recalled-")).count()
}

#[test]
fn a_function_nothing_is_known_about_is_asked_for_once() {
    let of_file = [
        "src/auth.rs is old",
        "src/auth.rs is new",
        "src/auth.rs is public",
    ];
    let p = Project::new(&of_file);
    let said = p.before_replacing("find(name)", "look_up(name)");
    assert_eq!(memories(&said).len(), 3, "{said}");
    // The file and the function, though the file took all the room.
    assert_eq!(looked_up(&p), 2);
}

#[test]
fn a_graph_in_use_is_asked_again() {
    let p = Project::new(&["`check_login` must not block"]);
    let lookup = ["recall-for-file", "src/auth.rs", "--symbol", "check_login"];
    let other = axildb::graph::GraphEngine::open(p.db()).unwrap();
    assert!(other.edge_count() > 0);
    let found = p.axil(&lookup);
    assert_eq!(found["matches"], 0, "{found}");
    assert!(found["symbols_skipped"].is_string(), "{found}");
    assert_eq!(p.before_replacing("find(name)", "look_up(name)"), "");
    assert_eq!(looked_up(&p), 0);
    drop(other);

    assert_eq!(p.axil(&lookup)["symbols_skipped"], Value::Null);
    let said = p.before_replacing("find(name)", "look_up(name)");
    let about_it = "[decisions about check_login] `check_login` must not block";
    assert_eq!(memories(&said), [about_it]);
}

#[test]
fn a_memory_need_not_have_a_summary() {
    let p = Project::new(&[]);
    p.axil(&[
        "store",
        "rules",
        r#"{"rule": "Never call `check_login` in a transaction"}"#,
    ]);
    p.axil(&["store", "notes", r#"{"content": "`check_login` is slow"}"#]);
    p.axil(&["maintain", "--if-stale"]);
    let lookup = [
        "recall-for-file",
        "src/auth.rs",
        "--only-symbols",
        "--symbol",
        "check_login",
    ];
    let found = p.axil(&lookup);
    assert_eq!(found["matches"], 2, "{found}");
}
