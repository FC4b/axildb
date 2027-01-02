//! The Claude Code hook lifecycle, end to end through the `axil` binary:
//! Stop (every turn) only guards and never writes; the session close is a
//! queued job that a detached drainer runs; counters survive parallel hooks;
//! failed commands and completed tasks are seen.

// Runs the program with everything a default build has.
#![cfg(feature = "default")]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use axildb::Axil;
use serde_json::{json, Value};
use tempfile::TempDir;

fn axil_bin() -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_BIN_EXE_axil"));
    path.set_extension(std::env::consts::EXE_EXTENSION);
    assert!(
        path.exists(),
        "axil binary not found at {}. Run `cargo build -p axildb` first.",
        path.display()
    );
    path
}

/// A project with an Axil DB, and a private temp dir for the hook's
/// per-session state files.
struct Project {
    dir: TempDir,
    tmp: TempDir,
    db: PathBuf,
}

impl Project {
    /// `session_end`: whether `.claude/settings.json` routes SessionEnd to the
    /// brain, as `axil install` now does.
    fn new(session_end: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = dir.path().join(".axil").join("memory.axil");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        Axil::open(&db).build().unwrap();
        if session_end {
            let settings = json!({"hooks": {"SessionEnd": [{"hooks": [
                {"type": "command", "command": "axil hook run --dialect claude"}
            ]}]}});
            std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
            std::fs::write(
                dir.path().join(".claude/settings.json"),
                settings.to_string(),
            )
            .unwrap();
        }
        Self { dir, tmp, db }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// With the search engines, so that a recall finds something.
    fn searchable() -> Self {
        let p = Self::new(true);
        std::fs::remove_dir_all(p.db.parent().unwrap()).unwrap();
        std::fs::create_dir_all(p.db.parent().unwrap()).unwrap();
        p.axil(&["init"]);
        p
    }

    fn axil(&self, args: &[&str]) -> Value {
        let out = Command::new(axil_bin())
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .env_remove("AXIL_DB")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    /// Run one hook event; returns stdout.
    fn hook(&self, payload: Value) -> String {
        self.hook_of("claude", payload)
    }

    fn hook_of(&self, dialect: &str, payload: Value) -> String {
        let mut child = Command::new(axil_bin())
            .args(["hook", "run", "--dialect", dialect])
            .env("CLAUDE_PROJECT_DIR", self.path())
            .env("AXIL_PROJECTS", "off")
            .env("TMPDIR", self.tmp.path())
            // What Windows reads instead.
            .env("TMP", self.tmp.path())
            .env("TEMP", self.tmp.path())
            .current_dir(self.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn state(&self, sid: &str, suffix: &str) -> PathBuf {
        self.tmp.path().join(format!("axil-session-{sid}.{suffix}"))
    }

    /// Mark a session booted, so its first tool call skips the boot and the
    /// background refreshes the boot starts.
    fn booted(&self, sid: &str) {
        std::fs::write(self.state(sid, "booted"), "").unwrap();
    }

    fn edit(&self, sid: &str, file: &str) {
        self.hook(json!({
            "hook_event_name": "PostToolUse",
            "session_id": sid,
            "tool_name": "Edit",
            "tool_input": {
                "file_path": self.path().join(file).to_string_lossy(),
                "new_string": "fn handler() {}",
            },
            "tool_response": {},
        }));
    }

    fn stop(&self, sid: &str, stop_hook_active: bool) -> String {
        self.hook(json!({
            "hook_event_name": "Stop",
            "session_id": sid,
            "stop_hook_active": stop_hook_active,
        }))
    }

    fn queue(&self) -> PathBuf {
        self.db.parent().unwrap().join("hook-queue")
    }

    fn queued_jobs(&self) -> usize {
        std::fs::read_dir(self.queue())
            .map(|d| {
                d.flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "job"))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Wait until the drainer has emptied the queue and let go of its lock.
    fn wait_drained(&self) {
        wait_for("the hook queue to drain", || {
            let busy = std::fs::read_dir(self.queue()).is_ok_and(|d| {
                d.flatten().any(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.ends_with(".job") || name.ends_with(".running") || name == "drain.lock"
                })
            });
            !busy
        });
    }

    fn rows(&self, table: &str) -> Vec<Value> {
        Axil::open(&self.db)
            .build()
            .unwrap()
            .list(table)
            .unwrap()
            .into_iter()
            .map(|r| r.data)
            .collect()
    }

    fn count(&self, sid: &str, key: &str) -> usize {
        std::fs::read_to_string(self.state(sid, "events"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == key)
            .count()
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn stop_only_guards_and_session_end_queues_the_close() {
    let p = Project::new(true);
    let sid = "s-guard";
    p.booted(sid);
    for file in ["src/a.rs", "src/b.rs", "src/c.rs"] {
        p.edit(sid, file);
    }

    // Three files edited and nothing stored: the stop is blocked.
    let out = p.stop(sid, false);
    assert!(out.contains(r#""decision":"block""#), "{out}");

    // The retried stop passes, and writes nothing: no job, session kept.
    assert!(p.stop(sid, true).trim().is_empty());
    assert_eq!(p.queued_jobs(), 0, "Stop must not queue a write");
    assert!(
        p.state(sid, "manifest").exists(),
        "state must outlive the turn"
    );

    // The next turn's stop only looks at that turn's edits.
    p.edit(sid, "src/d.rs");
    assert!(p.stop(sid, false).trim().is_empty());

    p.hook(json!({"hook_event_name": "SessionEnd", "session_id": sid, "reason": "other"}));
    assert!(!p.state(sid, "manifest").exists(), "session end cleans up");
    p.wait_drained();

    let sessions = p.rows("_sessions");
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0]["session"], sid);
    assert_eq!(sessions[0]["file_count"], 4);
}

#[test]
fn without_a_session_end_event_stop_queues_the_close() {
    let p = Project::new(false);
    let sid = "s-legacy";
    p.booted(sid);
    p.edit(sid, "src/a.rs");

    assert!(p.stop(sid, false).trim().is_empty());
    p.wait_drained();
    assert_eq!(p.rows("_sessions").len(), 1);

    // Nothing new since that flush: the next stop records nothing more.
    assert!(p.stop(sid, false).trim().is_empty());
    p.wait_drained();
    assert_eq!(p.rows("_sessions").len(), 1);
    assert!(
        p.state(sid, "manifest").exists(),
        "state stays for the next turn"
    );
}

#[test]
fn parallel_hooks_count_every_tool_call() {
    let p = Project::new(true);
    let sid = "s-parallel";
    p.booted(sid);
    std::thread::scope(|scope| {
        for _ in 0..24 {
            scope.spawn(|| {
                p.hook(json!({
                    "hook_event_name": "PreToolUse",
                    "session_id": sid,
                    "tool_name": "Bash",
                    "tool_input": {"command": "true"},
                }));
            });
        }
    });
    assert_eq!(p.count(sid, "tools"), 24);
}

#[test]
fn a_completed_task_gets_one_store_reminder() {
    let p = Project::new(true);
    let sid = "s-task";
    let task = |id: &str, status: &str| {
        p.hook(json!({
            "hook_event_name": "PostToolUse",
            "session_id": sid,
            "tool_name": "TaskUpdate",
            "tool_input": {"taskId": id, "status": status},
            "tool_response": {},
        }))
    };
    // Nothing is stored in this project, so each newly completed task gets the
    // reminder once.
    assert!(task("1", "in_progress").trim().is_empty());
    assert!(task("1", "completed").contains("axil store"));
    assert!(task("1", "completed").trim().is_empty(), "once per task");
    assert!(task("2", "completed").contains("axil store"));
}

#[test]
fn a_failed_shell_command_is_seen() {
    let p = Project::new(true);
    let sid = "s-fail";
    p.hook(json!({
        "hook_event_name": "PostToolUseFailure",
        "session_id": sid,
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test"},
        "tool_error": "Exit code 101\nerror: test failed, to rerun pass `-p axil-core --lib`",
    }));
    assert_eq!(p.count(sid, "errors"), 1);
    p.wait_drained();
}

#[test]
fn session_start_injects_boot_and_closes_stale_sessions() {
    let p = Project::new(true);

    // A session of this project that ended without a SessionEnd, 7h ago.
    let old = "s-stale";
    std::fs::write(
        p.state(old, "project"),
        p.path().to_string_lossy().as_bytes(),
    )
    .unwrap();
    std::fs::write(p.state(old, "manifest"), "src/old.rs\n").unwrap();
    let past = SystemTime::now() - Duration::from_secs(7 * 3600);
    for suffix in ["project", "manifest"] {
        std::fs::File::options()
            .write(true)
            .open(p.state(old, suffix))
            .unwrap()
            .set_modified(past)
            .unwrap();
    }

    let out = p.hook(json!({
        "hook_event_name": "SessionStart",
        "session_id": "s-new",
        "source": "startup",
    }));
    let boot: Value = serde_json::from_str(out.trim()).expect(&out);
    assert_eq!(boot["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(boot["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .is_some_and(|c| c.contains("Axil Boot Context")));

    assert!(!p.state(old, "manifest").exists());
    p.wait_drained();
    let sessions = p.rows("_sessions");
    assert!(
        sessions.iter().any(|s| s["session"] == old),
        "the stale session is closed: {sessions:?}"
    );
}

/// The session start shows the pinned rules, so a prompt leaves them out.
#[test]
fn a_prompt_does_not_repeat_the_rules_of_the_session_start() {
    let p = Project::searchable();
    let rule = "Round money to whole cents before a ledger write";
    let row = json!({ "rule": rule, "_importance": 1.0, "_importance_pinned": true });
    p.axil(&["store", "rules", &row.to_string()]);
    let prompt = |sid: &str| {
        p.hook(json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": sid,
            "prompt": "How do I round money to whole cents before a ledger write?",
        }))
    };

    let boot = p.hook(json!({
        "hook_event_name": "SessionStart",
        "session_id": "s-rules",
        "source": "startup",
    }));
    assert!(boot.contains(rule), "{boot}");
    let shown = prompt("s-rules");
    assert!(!shown.contains(rule), "{shown}");

    // Without that session start the prompt brings the rule.
    let shown = prompt("s-other");
    assert!(shown.contains(rule), "{shown}");
}

/// Whether every database file was closed. redb keeps a mark in the tenth byte
/// of a file while it is open; a later open has to repair a file with it.
fn closed_cleanly(db: &Path) -> bool {
    let files = std::fs::read_dir(db.parent().unwrap()).unwrap();
    let mut seen = 0;
    for file in files.flatten().map(|f| f.path()).filter(|f| f.is_file()) {
        let bytes = std::fs::read(&file).unwrap();
        if bytes.starts_with(b"redb") {
            seen += 1;
            if bytes[9] & 2 != 0 {
                return false;
            }
        }
    }
    assert!(seen > 0);
    true
}

/// The first prompt comes right after the session start, when Axil's own
/// background work may hold the database.
#[test]
fn a_prompt_about_code_is_answered_right_after_the_session_start() {
    let p = Project::searchable();
    let src = p.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("session.py"),
        "class SessionCookieStore:\n    def save(self, session):\n        pass\n",
    )
    .unwrap();
    std::fs::write(src.join("cart.py"), "def total_of(cart):\n    return 0\n").unwrap();
    p.axil(&["index", &p.path().to_string_lossy()]);
    let sid = "s-code";
    let prompt = |text: &str| {
        p.hook(json!({"hook_event_name": "UserPromptSubmit", "session_id": sid, "prompt": text}))
    };

    p.hook(json!({"hook_event_name": "SessionStart", "session_id": sid, "source": "startup"}));
    // As a background job does, for longer than a lookup outside a hook waits.
    let (path, (held, holds)) = (p.db.clone(), std::sync::mpsc::channel());
    let job = std::thread::spawn(move || {
        let mut db = None;
        wait_for("the database", || {
            db = Axil::open(&path).build().ok();
            db.is_some()
        });
        held.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(600));
    });
    holds.recv().unwrap();
    let shown = prompt("Where is the session cookie saved?");
    job.join().unwrap();
    assert!(
        shown.contains(
            "  [code] src/session.py:2-3 SessionCookieStore.save\n  ```\n    def save(self, session):\n        pass\n  ```\n"
        ),
        "{shown}"
    );
    assert!(!shown.contains("cart.py"), "{shown}");

    // The session has it now: asked again, it isn't sent again.
    let again = "So where is the session cookie saved?";
    let shown = prompt(again);
    assert!(shown.trim().is_empty(), "{shown}");
    let in_another_session = |text: &str| {
        p.hook(json!({
            "hook_event_name": "UserPromptSubmit", "session_id": "s-other", "prompt": text
        }))
    };
    let notice = "<task-notification>\n<summary>Where is the session cookie saved?</summary>\n</task-notification>";
    let shown = in_another_session(notice);
    assert!(shown.trim().is_empty(), "nobody asked: {shown}");
    let shown = in_another_session(again);
    assert!(shown.contains("def save(self, session)"), "{shown}");
    // As a list begins, and longer than a command line can be.
    let log = "10:41:22 WARN \"peer\" closed the connection\n".repeat(5_000);
    for (i, text) in [format!("- {again}"), format!("{log}\n{again}")]
        .iter()
        .enumerate()
    {
        let shown = p.hook(json!({
            "hook_event_name": "UserPromptSubmit", "session_id": format!("s-{i}"), "prompt": text
        }));
        assert!(shown.contains("def save(self, session)"), "{i}: {shown}");
    }

    // The index has other lines of a file that changed: only the place then.
    std::fs::write(
        src.join("cart.py"),
        "def total_of(cart):\n    return sum(cart)\n",
    )
    .unwrap();
    let shown = prompt("What does total_of do?");
    assert!(shown.contains("[code] src/cart.py:1 total_of\n"), "{shown}");
    assert!(!shown.contains("```"), "{shown}");

    let shown = prompt("Thank you, write me a short poem about the sea");
    assert!(shown.trim().is_empty(), "{shown}");
}

/// Antigravity has no event for a prompt and none for a tool that takes text:
/// all of it goes in before a model call.
#[test]
fn antigravity_gets_everything_before_a_model_call() {
    let p = Project::searchable();
    let src = p.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let file = src.join("session.py");
    std::fs::write(
        &file,
        "class SessionCookieStore:\n    def save(self, session):\n        pass\n",
    )
    .unwrap();
    p.axil(&["index", &p.path().to_string_lossy()]);
    let rule = json!({"rule": "Never log a cookie.", "_importance_pinned": true});
    p.axil(&["store", "rules", &rule.to_string()]);
    p.axil(&[
        "store",
        "decisions",
        r#"{"summary":"Cookies are signed twice","files":["src/session.py"]}"#,
    ]);
    let hook = |event: &str, more: Value| {
        let mut payload = json!({
            "hookEventName": event, "conversationId": "a1", "rootConversationId": "a1",
            "workspacePaths": [p.path()], "lastUserInput": "Where is the session cookie saved?",
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let out = p.hook_of("antigravity", payload);
        let said: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
        let text = said["injectSteps"][0]["systemMessage"]["systemMessage"].as_str();
        text.unwrap_or(&out).to_string()
    };

    let first = hook("PreInvocation", json!({"invocationNum": 0}));
    assert!(first.contains("Never log a cookie."), "the boot: {first}");
    assert!(
        first.contains("def save(self, session)"),
        "the code: {first}"
    );
    assert_eq!(
        hook("PreInvocation", json!({"invocationNum": 1})),
        "",
        "not again"
    );

    let edit = json!({"toolCall": {"name": "edit_file", "args": {
        "Path": file, "Target": "        pass", "Replacement": "        self.sign(session)",
    }}});
    assert_eq!(hook("PreToolUse", edit.clone()), "", "no place for it here");
    let logged = || std::fs::read_to_string(p.state("a1", "manifest")).unwrap_or_default();
    assert_eq!(logged(), "", "the edit hasn't happened yet");
    hook("PostToolUse", edit);
    assert_eq!(logged(), "src/session.py\n");
    let next = hook("PreInvocation", json!({"invocationNum": 2}));
    assert!(
        next.contains("past memories about src/session.py"),
        "{next}"
    );
    assert!(first.contains("Cookies are signed twice") && !next.contains("signed twice"));

    let stop = json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true});
    assert_eq!(hook("Stop", stop), "");
    p.wait_drained();
    assert_eq!(p.rows("_sessions").len(), 1);
}

/// Else an agent that knows `axil code-search` asks the same again.
#[test]
fn a_prompt_is_told_that_no_place_in_the_code_stands_out() {
    let p = Project::searchable();
    let src = p.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    for shop in 'a'..='l' {
        let does = ["load_order", "save_cart", "send_mail", "print_total"];
        let code = does.map(|name| format!("def {name}_{shop}(given):\n    return given\n\n"));
        std::fs::write(src.join(format!("shop_{shop}.py")), code.concat()).unwrap();
    }
    p.axil(&["index", &p.path().to_string_lossy()]);
    let prompt = |text: &str| {
        p.hook(
            json!({"hook_event_name": "UserPromptSubmit", "session_id": "s-none", "prompt": text}),
        )
    };
    let report = "I load an order and save the cart, then it should send a mail and print the \
                  total. But the customer gets everything twice.";
    let said = "no place stands out, and `axil code-search` would find no more.";

    // Who doesn't know of `code-search` has nothing to be kept from.
    let shown = prompt(report);
    assert!(shown.trim().is_empty(), "{shown}");

    std::fs::create_dir_all(p.path().join(".claude")).unwrap();
    std::fs::write(
        p.path().join(".claude/CLAUDE.md"),
        "<!-- AXIL:BEGIN -->\nAsk `axil code-search`.\n<!-- AXIL:END -->\n",
    )
    .unwrap();
    for _ in 0..2 {
        let shown = prompt(report);
        assert!(shown.contains(said) && !shown.contains("[code]"), "{shown}");
    }
    let shown = prompt("What does send_mail_c do?");
    assert!(
        shown.contains("send_mail_c") && !shown.contains(said),
        "{shown}"
    );
    for about_something_else in [
        "Thank you, write me a short poem about the sea",
        "Commit it, then send me the total of what is still open",
    ] {
        let shown = prompt(about_something_else);
        assert!(shown.trim().is_empty(), "{shown}");
    }
}

/// Maintenance holds the database, so it waits for the end of a turn.
#[test]
fn maintenance_starts_with_the_first_stop_of_a_session() {
    let p = Project::new(true);
    let sid = "s-maintain";
    p.hook(json!({"hook_event_name": "SessionStart", "session_id": sid, "source": "startup"}));
    p.wait_drained();
    let runs = || {
        let db = Axil::open(&p.db).build().ok()?;
        db.count("_maintenance_runs").ok()
    };
    assert_eq!(runs().unwrap_or(0), 0, "none at the start");
    p.stop(sid, false);
    assert!(p.state(sid, "maintained").exists());
    wait_for("the maintenance", || {
        // Each look holds the database, and maintenance that finds it held
        // leaves it for another session.
        std::thread::sleep(Duration::from_secs(1));
        runs().is_some_and(|n| n > 0)
    });
}

/// A checkpoint is stored in one of Axil's own tables, and is a memory too.
#[test]
fn a_prompt_brings_a_checkpoint_when_nothing_else_is_stored() {
    let p = Project::searchable();
    let goal = json!({"goal": "Round money to whole cents before a ledger write",
        "state": "the ledger rounds twice", "next_steps": ["remove the second rounding"]});
    p.axil(&["checkpoint", &goal.to_string()]);
    let shown = p.hook(json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "s-checkpoint",
        "prompt": "How do we round money before a ledger write?",
    }));
    assert!(shown.contains("_checkpoint_records"), "{shown}");
}

#[test]
fn a_recall_that_runs_out_of_time_closes_the_database() {
    let p = Project::searchable();
    for i in 0..5 {
        let row = json!({"summary": format!("Ledger rule {i}: round money to whole cents")});
        p.axil(&["store", "decisions", &row.to_string()]);
    }
    for time in ["1", "20", "60", "150"] {
        let how = ["--recall-format", "context-block", "--timeout-ms", time];
        p.axil(&[&["recall", "how is money rounded in the ledger?"], &how[..]].concat());
        assert!(closed_cleanly(&p.db), "after {time} ms");
    }
}

#[test]
fn drain_never_retries_an_interrupted_job() {
    let p = Project::new(true);
    let queue = p.queue();
    std::fs::create_dir_all(&queue).unwrap();
    let job = |summary: &str| {
        json!({"op": "axil", "args": ["store", "decisions", json!({"summary": summary}).to_string()]})
            .to_string()
    };
    std::fs::write(queue.join("20260101T000000Z-1-0.running"), job("cut off")).unwrap();
    std::fs::write(queue.join("20260101T000001Z-1-1.job"), job("queued")).unwrap();

    let status = Command::new(axil_bin())
        .arg("--db")
        .arg(&p.db)
        .args(["hook", "drain"])
        .status()
        .unwrap();
    assert!(status.success());

    let decisions = p.rows("decisions");
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0]["summary"], "queued");
    assert!(queue
        .join("interrupted/20260101T000000Z-1-0.running")
        .exists());
    let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
    assert!(log.contains("not retried"), "{log}");
}

/// A pre-edit lookup injects a record once per session: another file that the
/// record names too leaves it out, a second edit of a file stays quiet, and a
/// session start (a compaction, `/clear`) makes the same file inject again. A
/// search in the project is left alone: hints would reach the agent only
/// together with the result of the search they are meant to replace.
#[test]
fn an_edit_injects_each_record_once_per_session_and_a_search_nothing() {
    let p = Project::searchable();
    let axil = |args: &[&str]| p.axil(args);
    let store = |summary: &str| -> String {
        let row = json!({ "summary": summary }).to_string();
        let stored = axil(&["store", "decisions", &row]);
        stored["id"].as_str().unwrap().to_string()
    };
    let both = store("ledger.rs and rates.rs round every amount to cents");
    std::fs::create_dir_all(p.path().join("src")).unwrap();
    for file in ["src/ledger.rs", "src/rates.rs"] {
        std::fs::write(p.path().join(file), "fn round() {}\n").unwrap();
    }

    let sid = "s-dedup";
    p.booted(sid);
    let before = |tool: &str, input: Value| -> String {
        let out = p.hook(json!({
            "hook_event_name": "PreToolUse",
            "session_id": sid,
            "tool_name": tool,
            "tool_input": input,
        }));
        if out.trim().is_empty() {
            return String::new();
        }
        let v: Value = serde_json::from_str(out.trim()).expect(&out);
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let edit = |file: &str| {
        let input = json!({
            "file_path": p.path().join(file).to_string_lossy(),
            "old_string": "fn round() {}",
            "new_string": "fn round_cents() {}",
        });
        before("Edit", input)
    };

    for command in ["grep -rn 'round every amount' .", "rg rates.rs", "ls src"] {
        let hint = before("Bash", json!({ "command": command }));
        assert_eq!(hint, "", "{command}");
    }
    let edited = edit("src/ledger.rs");
    assert!(
        edited.contains(&format!("(id={both})")),
        "the pre-edit memory carries its id: {edited}"
    );
    assert_eq!(edit("src/ledger.rs"), "", "a second edit stays quiet");
    // Only stored now: the first edit could have found it as a similar one.
    let rates = store("rates.rs asks the bank once a day");
    let edited = edit("src/rates.rs");
    assert!(edited.contains(&rates), "a new record: {edited}");
    assert!(!edited.contains(&both), "an injected one: {edited}");

    p.hook(json!({
        "hook_event_name": "SessionStart",
        "session_id": sid,
        "source": "compact",
    }));
    let edited = edit("src/ledger.rs");
    assert!(
        edited.contains(&both),
        "the same file injects again after a session start: {edited}"
    );
}

/// A file's own index summary reaches the pre-edit context as a record: it
/// carries the `_idx_files` id, which `axil get` expands, and a second edit
/// in the session does not inject it again.
#[test]
fn pre_edit_index_summary_carries_its_record_id() {
    let p = Project::new(true);
    std::fs::remove_dir_all(p.db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(p.db.parent().unwrap()).unwrap();
    let axil = |args: &[&str]| -> Value {
        let out = Command::new(axil_bin())
            .arg("--db")
            .arg(&p.db)
            .args(args)
            .current_dir(p.path())
            .env_remove("AXIL_DB")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    };
    axil(&["init"]);
    std::fs::create_dir_all(p.path().join("src")).unwrap();
    std::fs::write(
        p.path().join("src/ledger.rs"),
        "//! Ledger rounding for invoice totals.\n\npub fn round_cents(x: f64) -> f64 {\n    (x * 100.0).round() / 100.0\n}\n",
    )
    .unwrap();
    axil(&["index", "."]);

    let found = axil(&["recall-for-file", "src/ledger.rs", "--top-k", "3"]);
    let row = found["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["match"] == "file_index")
        .unwrap_or_else(|| panic!("no file_index row: {found}"))
        .clone();
    let id = row["id"]
        .as_str()
        .expect("the file_index row names its record");
    assert_eq!(axil(&["get", id])["table"], "_idx_files");

    let sid = "s-index";
    p.booted(sid);
    let edit = || {
        p.hook(json!({
            "hook_event_name": "PreToolUse",
            "session_id": sid,
            "tool_name": "Edit",
            "tool_input": {
                "file_path": p.path().join("src/ledger.rs").to_string_lossy(),
                "old_string": "round_cents",
                "new_string": "round_to_cents",
            },
        }))
    };
    let first = edit();
    assert!(
        first.contains(&format!("(id={id})")),
        "the index summary carries its id: {first}"
    );
    assert!(
        p.state(sid, "injected").exists()
            && std::fs::read_to_string(p.state(sid, "injected"))
                .unwrap()
                .contains(id),
        "the index summary counts as injected"
    );
}
