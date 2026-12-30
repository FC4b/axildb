//! Asking another project on this computer, end to end through the `axil`
//! binary: how a project gets on the map, how a prompt that names one is
//! answered, and what `--project` and the MCP tools give out.

// Runs the program with everything a default build has.
#![cfg(feature = "default")]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};
use tempfile::TempDir;

/// A computer with projects: a map of its own, and a temp folder beside the
/// projects, since one inside the temp folder, or in `/tmp`, isn't put on the
/// map.
struct Computer {
    dir: TempDir,
}

impl Computer {
    /// With the projects `web` and `ledger`, both with an Axil database.
    fn new() -> Self {
        let computer = Self {
            dir: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
        };
        std::fs::create_dir_all(computer.dir.path().join("tmp")).unwrap();
        for name in ["web", "ledger"] {
            let root = computer.root(name);
            std::fs::create_dir_all(root.join(".axil")).unwrap();
            let db = root.join(".axil/memory.axil");
            axildb::Axil::open(&db).build().unwrap();
        }
        computer
    }

    fn root(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, project: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_axil"));
        let tmp = self.dir.path().join("tmp");
        command
            .current_dir(self.root(project))
            .env("AXIL_PROJECTS", self.dir.path().join("projects.toml"))
            .env("CLAUDE_PROJECT_DIR", self.root(project))
            .env("AXIL_DAEMON", "off")
            .env_remove("AXIL_DB")
            .envs(["TMPDIR", "TMP", "TEMP"].map(|name| (name, tmp.clone())));
        command
    }

    fn run(&self, project: &str, args: &[&str]) -> Output {
        self.command(project).args(args).output().unwrap()
    }

    /// What `args` prints, run in `project`.
    fn axil(&self, project: &str, args: &[&str]) -> String {
        let out = self.run(project, args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    }

    /// What `args`, which fails, says about it.
    fn refused(&self, project: &str, args: &[&str]) -> String {
        let out = self.run(project, args);
        assert!(!out.status.success(), "{args:?} went through");
        stderr(&out)
    }

    /// `lines` given to `args` on stdin.
    fn talk(&self, project: &str, args: &[&str], lines: &[Value]) -> String {
        let mut child = self
            .command(project)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
        drop(stdin);
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }

    fn hook(&self, project: &str, event: &str, prompt: &str) -> String {
        let payload = json!({
            "hook_event_name": event,
            "session_id": "s1",
            "cwd": self.root(project),
            "prompt": prompt,
        });
        self.talk(project, &["hook", "run", "--dialect", "claude"], &[payload])
    }

    fn starts(&self, project: &str) {
        self.hook(project, "SessionStart", "");
    }

    fn names(&self) -> Vec<String> {
        let map: Value = serde_json::from_str(&self.axil("web", &["projects", "--json"])).unwrap();
        let all = map["projects"].as_array().unwrap().iter();
        all.map(|p| p["name"].as_str().unwrap().into()).collect()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn at(root: &Path) -> axildb::Axil {
    axildb::Axil::open(root.join(".axil/memory.axil"))
        .build()
        .unwrap()
}

#[test]
fn a_project_is_on_the_map_from_its_first_session_until_it_is_hidden() {
    let computer = Computer::new();
    assert!(computer.names().is_empty());
    computer.starts("ledger");
    computer.starts("web");
    assert_eq!(computer.names(), ["ledger", "web"]);
    let shown = computer.axil("web", &["projects"]);
    assert!(shown.starts_with("ledger · "), "{shown}");

    computer.axil("ledger", &["projects", "hide"]);
    assert_eq!(computer.names(), ["web"]);
    computer.starts("ledger");
    assert_eq!(computer.names(), ["web"], "it came back by itself");
    computer.axil("ledger", &["projects", "share"]);
    assert_eq!(computer.names(), ["ledger", "web"]);

    // One that is gone is told as such, and can be taken off.
    std::fs::remove_dir_all(computer.root("ledger")).unwrap();
    let shown = computer.axil("web", &["projects"]);
    assert!(shown.contains("ledger (not there now)"), "{shown}");
    computer.axil("web", &["projects", "forget", "ledger"]);
    assert_eq!(computer.names(), ["web"]);
}

#[test]
fn forgetting_takes_an_old_place_and_never_the_live_one() {
    let computer = Computer::new();
    computer.starts("web");
    for name in ["old1/web", "old2/web"] {
        let root = computer.root(name);
        std::fs::create_dir_all(root.join(".axil")).unwrap();
        at(&root);
        // A session would leave a process at work in the folder.
        computer.axil("web", &["projects", "share", root.to_str().unwrap()]);
        std::fs::remove_dir_all(&root).unwrap();
    }
    // The one that is there is meant when it is asked.
    computer.axil("ledger", &["fts", "x", "--project", "web"]);
    let why = computer.refused("ledger", &["projects", "forget", "web"]);
    assert!(
        why.contains("/old1/web") && why.contains("/old2/web"),
        "{why}"
    );
    let old = computer.root("old1/web");
    computer.axil("ledger", &["projects", "forget", old.to_str().unwrap()]);
    computer.axil("ledger", &["projects", "forget", "web"]);
    assert_eq!(computer.names(), ["web"]);
    computer.axil("ledger", &["fts", "x", "--project", "web"]);
}

#[test]
fn a_project_marked_as_private_isnt_asked_even_while_on_the_map() {
    let computer = Computer::new();
    computer.starts("ledger");
    // As another computer's `hide` leaves it when the folder is synced.
    std::fs::write(computer.root("ledger").join(".axil/private"), "").unwrap();
    let why = computer.refused("web", &["fts", "a", "--project", "ledger"]);
    assert!(why.contains("no project 'ledger' is known here"), "{why}");
    assert!(!why.contains("There are"), "{why}");
    let told = computer.hook("web", "UserPromptSubmit", "how does ledger round it?");
    assert!(!told.contains("--project"), "{told}");
    assert!(computer.names().is_empty());

    // A project can be hidden by its folder before it ever was at work.
    let web = computer.root("web");
    computer.axil("ledger", &["projects", "hide", web.to_str().unwrap()]);
    computer.starts("web");
    assert!(computer.names().is_empty());
}

#[test]
fn a_prompt_that_names_another_project_says_how_to_ask_it() {
    let computer = Computer::new();
    for name in ["billing", "mailer"] {
        std::fs::create_dir_all(computer.root(name).join(".axil")).unwrap();
        at(&computer.root(name));
    }
    for name in ["billing", "mailer", "ledger", "web"] {
        computer.starts(name);
    }
    let ask = |prompt| computer.hook("web", "UserPromptSubmit", prompt);

    let quiet = ask("how does the web page show a booking?");
    assert!(!quiet.contains("--project"), "{quiet}");
    let told = ask("how does ledger round a booking?");
    assert_eq!(told.matches("[axil] The project ledger is in ").count(), 1);
    assert!(told.contains("axil code-search \"<name or words>\" --project ledger"));

    let again = ask("and where does ledger store it?");
    assert!(!again.contains("--project"), "told twice: {again}");
    // Those that were told don't take the place of a new one.
    assert!(ask("does billing do it?").contains("--project billing"));
    let third = ask("compare ledger, billing and mailer");
    assert!(third.contains("--project mailer"), "{third}");
    assert_eq!(third.matches("[axil] The project ").count(), 1, "{third}");
    // After a compaction the line is gone from the context.
    computer.starts("web");
    assert!(ask("where does ledger store it?").contains("--project ledger"));
}

#[test]
fn another_project_answers_but_for_what_it_keeps_to_itself() {
    let computer = Computer::new();
    std::fs::remove_dir_all(computer.root("ledger").join(".axil")).unwrap();
    std::fs::create_dir_all(computer.root("ledger").join(".axil")).unwrap();
    computer.axil("ledger", &["--db", ".axil/memory.axil", "init"]);
    at(&computer.root("ledger"))
        .set_consent_default("secrets", Some(json!({"kind": "private"})), None)
        .unwrap();
    let store = |table: &str, text: &str| {
        let record = json!({ "summary": text }).to_string();
        let stored = computer.axil("ledger", &["store", table, &record]);
        let stored: Value = serde_json::from_str(&stored).unwrap();
        stored["id"].as_str().unwrap().to_string()
    };
    let open = store("decisions", "Bookings round half to even");
    let kept = store("secrets", "Bookings of the board round up");
    computer.starts("ledger");

    // Both are found at home, one of them from outside.
    let search = ["fts", "bookings", "--limit", "5"];
    let from_web = [&search[..], &["--project", "ledger"]].concat();
    let home = computer.axil("ledger", &search);
    assert!(home.contains(&open) && home.contains(&kept), "{home}");
    let out = computer.run("web", &from_web);
    let found = String::from_utf8_lossy(&out.stdout);
    assert!(found.contains(&open) && !found.contains(&kept), "{found}");
    assert!(stderr(&out).contains("[axil] project ledger in "));
    let get = |id: &str| computer.run("web", &["get", id, "--project", "Ledger"]);
    assert!(get(&open).status.success());
    assert!(!get(&kept).status.success());
    // Nor a piece of it.
    let long = store("secrets", &"The board rounds up its bookings. ".repeat(120));
    let pieces: Vec<String> = at(&computer.root("ledger"))
        .list("_recall_chunks")
        .unwrap()
        .into_iter()
        .filter(|piece| piece.data["source_record"] == long.as_str())
        .map(|piece| piece.id.to_string())
        .collect();
    assert!(!pieces.is_empty());
    assert!(!get(&pieces[0]).status.success());
    assert!(computer
        .run("ledger", &["get", &pieces[0]])
        .status
        .success());

    // Over MCP too, and the server says whose answer it is.
    let call = |id, project: &str| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "recall",
            "arguments": {"query": "how are bookings rounded", "project": project},
        }})
    };
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2024-11-05", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"},
    }});
    let said = computer.talk("web", &["mcp"], &[init, call(2, "ledger"), call(3, "shop")]);
    let answer = |id| {
        let mut replies = said
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        let reply = replies.find(|reply| reply["id"] == id).unwrap();
        reply["result"].to_string()
    };
    let found = answer(2);
    assert!(found.contains("project ledger in "), "{found}");
    assert!(found.contains(&open) && !found.contains(&kept), "{found}");
    assert!(
        answer(3).contains("no project 'shop' is known here"),
        "{said}"
    );

    // It is asked, never written.
    let why = computer.refused("web", &["store", "decisions", "{}", "--project", "ledger"]);
    assert!(why.contains("--project works with recall"), "{why}");
}

#[test]
fn a_project_whose_mcp_server_runs_says_so() {
    let computer = Computer::new();
    computer.starts("ledger");
    // Held as that server holds it.
    let _server = at(&computer.root("ledger"));
    let why = computer.refused("web", &["fts", "bookings", "--project", "ledger"]);
    assert!(why.contains("most likely by an MCP server"), "{why}");
    assert!(
        why.contains("/ledger"),
        "it tells where the files are: {why}"
    );
}

#[test]
fn the_commands_of_workspaces_say_what_came_instead() {
    let computer = Computer::new();
    for args in [
        &["workspace", "init"][..],
        &["recall-across", "--members", "ledger", "bookings"],
        &["consent", "show"],
        &["bridge", "auto", "--dry-run"],
    ] {
        let why = computer.refused("web", args);
        assert!(why.contains("axil projects"), "{args:?}: {why}");
    }
}
