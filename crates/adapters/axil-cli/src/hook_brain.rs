//! Axil Brain — agent lifecycle hook runtime.
//!
//! Rust port of the former `.claude/hooks/axil-brain.sh` and
//! `store-on-task-complete.sh`. Living inside the binary removes the
//! bash + jq dependency, runs natively on Windows, and gives the hook
//! logic real unit tests. The CLI entry is `axil hook run --dialect <d>`;
//! the agent harness pipes the event JSON to stdin and reads the
//! dialect's response JSON (or injected context text) from stdout.
//!
//! A *dialect* is the JSON contract one agent family speaks. The brain
//! normalizes every dialect into canonical events (`EventKind`) and tool
//! actions (`ToolAction`), runs one shared cognitive loop over them, and
//! emits responses back in the dialect's own shape. `claude` covers
//! Claude Code; `codex`, `copilot`, and `droid` speak the same
//! shell-hook style with different field spellings; the Gemini-lineage
//! tools (Antigravity CLI, Qwen Code) arrive with their wave.
//!
//! The shared loop:
//!   user prompt      — inject a <context> block from recall
//!   session start    — boot push, and queue the close of this project's
//!                      sessions that went quiet without a session end
//!                      (installs without a session-start event emulate it
//!                      on the first pre-tool call via a sentinel)
//!   pre file-edit    — recall-for-file + store nudge
//!   pre shell        — axil-first search gate / paired search
//!   post file-edit   — manifest + snippet accumulation
//!   post shell       — heartbeat, commit capture, error capture
//!   post file-read   — fallback capture after empty recalls
//!   post todo-update — store reminder when a task completes and nothing
//!                      narrative was stored in the last hour
//!   stop             — narrative guard. Stop fires every turn, so it keeps
//!                      the session's state; dialects with no session-end
//!                      event also queue the session close here
//!   session end      — queue the session close, clean up
//!
//! Hooks never write to the database themselves. Each write becomes a job
//! file in the database's queue, `<db dir>/hook-queue/` for `memory.axil`
//! (the intent log; see [`queue_dir`]), and one detached
//! `axil hook drain` runs them, so a harness timeout can never kill a write
//! mid-commit. Lookups run with the slow-query log off for the same reason.
//!
//! Prompt and pre-tool injections skip records this session already put in
//! front of the model (`<sid>.injected`); a session start, which also follows
//! a compaction or `/clear`, forgets them.
//!
//! Every path is best-effort: a memory hook must never break the agent
//! loop, so child failures are swallowed and the process always exits 0
//! once the input parses.
//!
//! A hook has a budget ([`hook_budget`]), inside the harness's timeout for
//! its event: no lookup is started past it, and a lookup's child is killed
//! at it.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use axil_core::TableIndexState;

use crate::detach::{spawn_detached, Log};

/// The most record ids a session remembers injecting. Past this the older
/// half is forgotten, so the state file stays small and a long session can
/// see an old memory again.
const INJECTED_IDS_MAX: usize = 512;

/// A session whose state files have been idle this long ended without a
/// session-end event (closed terminal, crash); the next session start in the
/// same project queues its close.
const STALE_SESSION_SECS: u64 = 6 * 3600;

/// Narrative tables that satisfy the Stop guard. If you add a new
/// narrative table, update both constants (list + human text).
const NARRATIVE_TABLES: &[&str] = &[
    "decisions",
    "errors",
    "context",
    "commits",
    "_checkpoint_records",
];
const NARRATIVE_TABLES_TEXT: &str = "decisions/errors/context/commits/checkpoint";

/// Cap the problems file so a runaway session (hundreds of empty recalls)
/// can't bloat the queue and the eventual session-heal load.
const PROBLEMS_MAX_BYTES: u64 = 262_144;

/// Cap the `axil hook capture` debug log — plenty for a probe session,
/// bounded if someone leaves it wired.
const CAPTURE_MAX_BYTES: u64 = 4_194_304;

// ── Dialect layer ────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dialect {
    Claude,
    Codex,
    Copilot,
    Droid,
    /// The legacy Gemini CLI contract (settings.json hooks, snake_case
    /// stdin, hookSpecificOutput.additionalContext) — spoken by Qwen Code,
    /// which forked Gemini CLI before Google's Antigravity rewrite.
    Gemini,
    /// Antigravity CLI (`agy`) rewrote the contract: 5 events, camelCase
    /// stdin (`toolCall.args`), context via PreInvocation `injectSteps`,
    /// no session-start event, Stop blocks with `decision: "continue"`.
    Antigravity,
}

impl Dialect {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "copilot" => Some(Self::Copilot),
            "droid" => Some(Self::Droid),
            "gemini" | "qwen" => Some(Self::Gemini),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

/// Canonical lifecycle events the brain reasons about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EventKind {
    UserPrompt,
    SessionStart,
    PreTool,
    PostTool,
    Stop,
    SessionEnd,
    /// Fires before every model call (Antigravity's PreInvocation) — the
    /// only context-injection channel that dialect has. Carries the boot
    /// on first fire and flushes queued context after that.
    PreModel,
}

/// Canonical tool actions, extracted from each dialect's tool payloads.
#[derive(Debug, PartialEq)]
enum ToolAction {
    FileEdit {
        path: String,
        /// New content/patch snippet, when the dialect exposes it.
        snippet: Option<String>,
        /// The text that goes away and the one that takes its place, for each
        /// piece the edit replaces. Empty for a whole file, and when the
        /// dialect doesn't say.
        replaced: Vec<(String, String)>,
    },
    FileRead {
        path: String,
        offset: i64,
        limit: i64,
    },
    Shell {
        command: String,
        /// Post-tool only.
        exit_code: i64,
        stdout: String,
        stderr: String,
    },
    Todo {
        completed_count: i64,
    },
    /// One task marked completed (Claude Code's `TaskUpdate`), identified so
    /// the reminder fires once per task.
    TaskCompleted {
        task_id: String,
    },
    Other,
}

/// One parsed hook invocation, dialect-agnostic.
struct HookEvent {
    kind: EventKind,
    session_id: String,
    cwd: Option<String>,
    prompt: Option<String>,
    /// Harness already forced a continue for this stop — don't block again.
    stop_hook_active: bool,
    tool: Option<ToolAction>,
}

const SUPPORTED_DIALECTS: &str = "claude, codex, copilot, droid, antigravity, qwen";

/// Parse the dialect string or fail loudly — a bad value is a wiring
/// mistake in someone's hook config, not a runtime input to swallow.
fn parse_dialect(dialect: &str) -> Result<Dialect> {
    Dialect::parse(dialect).ok_or_else(|| {
        anyhow::anyhow!("unknown hook dialect '{dialect}' (supported: {SUPPORTED_DIALECTS})")
    })
}

/// Map one dialect's stdin JSON onto the canonical [`HookEvent`].
fn parse_event(dialect: Dialect, input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    match dialect {
        Dialect::Claude => parse_claude(input, event_override),
        Dialect::Codex => parse_codex(input, event_override),
        Dialect::Copilot => parse_copilot(input, event_override),
        Dialect::Droid => parse_droid(input, event_override),
        Dialect::Gemini => parse_gemini(input, event_override),
        Dialect::Antigravity => parse_antigravity(input, event_override),
    }
}

/// Read the hook payload from stdin, tolerant of agents that send the JSON
/// but DON'T close stdin (observed with Antigravity's `agy`: a plain
/// `read_to_string` there blocks forever waiting for an EOF that never
/// comes, hanging the hook and the whole agent turn). Strategy: read in a
/// detached thread, and return as soon as the buffer parses as complete
/// JSON — no EOF required. Falls back to whatever arrived if EOF or a hard
/// deadline comes first. Returns None on empty input.
fn read_hook_stdin() -> Option<String> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    // Detached reader: pushes each chunk as it arrives. If stdin never
    // closes, this thread blocks in read() forever — harmless, the process
    // exits when main returns regardless of live threads.
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut stdin = std::io::stdin();
        let mut chunk = [0u8; 8192];
        loop {
            match stdin.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(chunk[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        // As soon as what we have is valid JSON, we're done — this is the
        // fast path when the agent sent one complete object and stalled.
        if !buf.is_empty() {
            if let Ok(s) = std::str::from_utf8(&buf) {
                if serde_json::from_str::<Value>(s.trim()).is_ok() {
                    return Some(s.to_string());
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(250))) {
            Ok(chunk) => buf.extend_from_slice(&chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break, // EOF
        }
    }
    let s = String::from_utf8_lossy(&buf).into_owned();
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

pub(crate) fn run(dialect: &str, event_override: Option<&str>) -> Result<i32> {
    let dialect = parse_dialect(dialect)?;

    let Some(raw) = read_hook_stdin() else {
        return Ok(0);
    };
    let input: Value = match serde_json::from_str(raw.trim()) {
        Ok(v) => v,
        Err(_) => return Ok(0),
    };

    let Some(event) = parse_event(dialect, &input, event_override) else {
        return Ok(0);
    };
    let Some(ctx) = HookCtx::new(dialect, event) else {
        return Ok(0);
    };
    // Never propagate internal errors to the agent loop: report and exit 0.
    if let Err(e) = ctx.dispatch() {
        eprintln!("[axil hook] warn: {e}");
    }
    Ok(0)
}

/// A one-line summary of what the dialect parser extracted from a payload —
/// the debug view for the `capture` probe. A tool that comes out as `other`
/// next to a raw payload that clearly names a file edit or command is a
/// mapping miss to fix in this module.
fn tool_summary(tool: &ToolAction) -> Value {
    match tool {
        ToolAction::FileEdit { path, .. } => json!({"kind": "file_edit", "path": path}),
        ToolAction::FileRead { path, offset, limit } => {
            json!({"kind": "file_read", "path": path, "offset": offset, "limit": limit})
        }
        ToolAction::Shell {
            command,
            exit_code,
            ..
        } => json!({"kind": "shell", "command": command, "exit_code": exit_code}),
        ToolAction::Todo { completed_count } => {
            json!({"kind": "todo", "completed_count": completed_count})
        }
        ToolAction::TaskCompleted { task_id } => {
            json!({"kind": "task_completed", "task_id": task_id})
        }
        ToolAction::Other => json!({"kind": "other"}),
    }
}

/// `axil hook capture --dialect <d>` — a debugging probe. Records the raw
/// hook payload AND what the dialect parser understood from it to
/// `.axil/hook-capture.jsonl`, then runs the normal loop so the session
/// still functions while you record. Wire it as an agent's hook command
/// temporarily, drive a session, then inspect the file to confirm (or
/// correct) a dialect's field mappings against what the agent really sends.
pub(crate) fn capture(dialect: &str, event_override: Option<&str>) -> Result<i32> {
    let d = parse_dialect(dialect)?;

    let Some(raw) = read_hook_stdin() else {
        return Ok(0);
    };
    let trimmed = raw.trim();
    // Keep the parse result and the original text separately: a payload that
    // ISN'T valid JSON is the most debug-worthy case, so it must reach the
    // log verbatim rather than collapsing to null.
    let parsed_json: Option<Value> = serde_json::from_str(trimmed).ok();
    let input = parsed_json.clone().unwrap_or(Value::Null);
    let event = parse_event(d, &input, event_override);

    // Resolve the project dir the same way HookCtx does, so the capture log
    // lands in the same `.axil/` the loop uses.
    let cwd_hint = event.as_ref().and_then(|e| e.cwd.clone());
    let project_dir = project_dir_env_var(d)
        .and_then(std::env::var_os)
        .map(PathBuf::from)
        .or_else(|| cwd_hint.map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let parsed = event.as_ref().map(|e| {
        json!({
            "event": format!("{:?}", e.kind),
            "session_id": e.session_id,
            "cwd": e.cwd,
            "tool": e.tool.as_ref().map(tool_summary),
        })
    });
    let record = json!({
        "at": now_iso(),
        "dialect": dialect,
        "event_override": event_override,
        "parsed": parsed,          // what the brain understood
        // What the agent actually sent — the parsed JSON, or the raw text
        // when it wasn't JSON (exactly the case worth capturing).
        "raw": parsed_json.unwrap_or_else(|| json!(trimmed)),
    });

    // Cap the log like the problems file — a probe left wired on Edit/Write
    // otherwise grows unbounded (it lives in .axil/, not the swept tmp dir).
    let axil_dir = project_dir.join(".axil");
    let _ = std::fs::create_dir_all(&axil_dir);
    let cap_path = axil_dir.join("hook-capture.jsonl");
    let over_cap = std::fs::metadata(&cap_path)
        .map(|m| m.len() >= CAPTURE_MAX_BYTES)
        .unwrap_or(false);
    if !over_cap {
        append_line(&cap_path, &record.to_string());
    }

    // Still run the real loop so wiring `capture` doesn't break the session.
    if let Some(event) = event {
        if let Some(ctx) = HookCtx::new(d, event) {
            let _ = ctx.dispatch();
        }
    }
    Ok(0)
}

// ── Dialect parsers ──────────────────────────────────────────────────
// Each maps one agent's stdin JSON onto the canonical HookEvent. Field
// spellings differ per tool; the loop itself never looks at raw JSON.

/// Claude Code: `hook_event_name` / `tool_name` / `tool_input` /
/// `tool_response`, snake_case fields, no session-start event.
fn parse_claude(input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    let raw_event = event_override
        .map(str::to_string)
        .or_else(|| str_field(input, "hook_event_name"))?;
    let kind = match raw_event.as_str() {
        "UserPromptSubmit" => EventKind::UserPrompt,
        "SessionStart" => EventKind::SessionStart,
        "PreToolUse" => EventKind::PreTool,
        "PostToolUse" | "PostToolUseFailure" => EventKind::PostTool,
        "Stop" => EventKind::Stop,
        "SessionEnd" => EventKind::SessionEnd,
        _ => return None,
    };
    let tool_name = str_field(input, "tool_name").unwrap_or_default();
    let tool = match kind {
        // A failed tool call arrives as its own event, with the failure text
        // in `tool_error` instead of a `tool_response`.
        EventKind::PostTool if raw_event == "PostToolUseFailure" => {
            Some(claude_failed_tool_action(input, &tool_name))
        }
        EventKind::PreTool | EventKind::PostTool => Some(claude_tool_action(input, &tool_name)),
        _ => None,
    };
    Some(HookEvent {
        kind,
        session_id: str_field(input, "session_id")?,
        cwd: str_field(input, "cwd"),
        prompt: str_field(input, "prompt"),
        stop_hook_active: input
            .get("stop_hook_active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tool,
    })
}

fn claude_tool_action(input: &Value, tool_name: &str) -> ToolAction {
    match tool_name {
        "Edit" | "Write" => {
            let Some(path) = nested_str(input, &["tool_input", "file_path"]) else {
                return ToolAction::Other;
            };
            let snippet_field = if tool_name == "Edit" {
                "new_string"
            } else {
                "content"
            };
            let snippet = nested_str(input, &["tool_input", snippet_field]);
            let old = nested_str(input, &["tool_input", "old_string"]);
            ToolAction::FileEdit {
                path,
                replaced: replaced(old, snippet.as_ref()),
                snippet,
            }
        }
        "Read" => {
            let Some(path) = nested_str(input, &["tool_input", "file_path"]) else {
                return ToolAction::Other;
            };
            ToolAction::FileRead {
                path,
                offset: nested_i64(input, &["tool_input", "offset"]).unwrap_or(1),
                limit: nested_i64(input, &["tool_input", "limit"]).unwrap_or(2000),
            }
        }
        "Bash" => ToolAction::Shell {
            command: nested_str(input, &["tool_input", "command"]).unwrap_or_default(),
            exit_code: response_exit_code(input),
            stdout: response_str(input, &["stdout", "output"]),
            stderr: response_str(input, &["stderr"]),
        },
        "TodoWrite" => ToolAction::Todo {
            completed_count: input
                .get("tool_input")
                .and_then(|t| t.get("todos"))
                .and_then(Value::as_array)
                .map(|todos| {
                    todos
                        .iter()
                        .filter(|t| t.get("status").and_then(Value::as_str) == Some("completed"))
                        .count() as i64
                })
                .unwrap_or(0),
        },
        // The task tools replaced TodoWrite; a completion is one TaskUpdate.
        "TaskUpdate" => {
            let input = input.get("tool_input");
            let completed =
                input.and_then(|t| t.get("status")).and_then(Value::as_str) == Some("completed");
            let task_id = ["taskId", "task_id", "id"]
                .iter()
                .find_map(|k| input.and_then(|t| t.get(*k)))
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string));
            match (completed, task_id) {
                (true, Some(task_id)) => ToolAction::TaskCompleted { task_id },
                _ => ToolAction::Other,
            }
        }
        _ => ToolAction::Other,
    }
}

/// A `PostToolUseFailure` payload. Only shell failures matter to the brain
/// (error capture); the text is `tool_error`, usually led by "Exit code N".
fn claude_failed_tool_action(input: &Value, tool_name: &str) -> ToolAction {
    if tool_name != "Bash" {
        return ToolAction::Other;
    }
    let error = match input.get("tool_error") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let exit_code = error
        .strip_prefix("Exit code ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|n| *n != 0)
        .unwrap_or(1);
    ToolAction::Shell {
        command: nested_str(input, &["tool_input", "command"]).unwrap_or_default(),
        exit_code,
        stdout: error,
        stderr: String::new(),
    }
}

/// OpenAI Codex CLI. Deliberately Claude Code wire-compatible: same event
/// spellings, snake_case stdin, camelCase stdout — per the generated
/// schemas in openai/codex (codex-rs/hooks/schema). Tool names differ:
/// the shell tool is literally `Bash`, file edits arrive as `apply_patch`.
fn parse_codex(input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    let mut ev = parse_claude(input, event_override)?;
    if matches!(ev.kind, EventKind::PreTool | EventKind::PostTool) {
        let tool_name = str_field(input, "tool_name").unwrap_or_default();
        ev.tool = Some(codex_tool_action(input, &tool_name));
    }
    Some(ev)
}

fn codex_tool_action(input: &Value, tool_name: &str) -> ToolAction {
    match tool_name {
        // tool_input is schema-`any`; tolerate both a command string and
        // an argv array.
        "Bash" => ToolAction::Shell {
            command: shell_command_from(input),
            exit_code: response_exit_code(input),
            stdout: response_str(input, &["stdout", "output", "aggregated_output"]),
            stderr: response_str(input, &["stderr"]),
        },
        // Codex edits files through apply_patch; the patch body names the
        // touched file(s) — surface the first as the edited path. Observed
        // live: real Codex puts the patch body in `tool_input.command`
        // (the docs' `input`/`patch` never appear); keep those as fallbacks.
        "apply_patch" => {
            let patch = nested_str(input, &["tool_input", "command"])
                .or_else(|| nested_str(input, &["tool_input", "input"]))
                .or_else(|| nested_str(input, &["tool_input", "patch"]))
                .unwrap_or_default();
            match first_patch_path(&patch) {
                Some(path) => ToolAction::FileEdit {
                    path,
                    replaced: replaced_by_patch(&patch),
                    snippet: Some(patch),
                },
                None => ToolAction::Other,
            }
        }
        // Matcher aliases Edit/Write exist but hook input still reports
        // apply_patch; keep the Claude shapes as a fallback for future
        // tool surfacing.
        _ => claude_tool_action(input, tool_name),
    }
}

/// GitHub Copilot CLI. Two payload formats exist, selected by the event
/// name the hook was REGISTERED under: camelCase events → camelCase
/// fields and NO event name in the payload; PascalCase events ("VS Code
/// compatible") → snake_case fields + `hook_event_name`. Axil's config
/// writer registers PascalCase so the payload is self-describing; the
/// camelCase spellings are still accepted for hand-written configs
/// (which then need `--event`).
fn parse_copilot(input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    let raw_event = event_override
        .map(str::to_string)
        .or_else(|| str_field(input, "hook_event_name"))
        .or_else(|| str_field(input, "eventName"))?;
    let kind = match raw_event.as_str() {
        // PascalCase alias is UserPromptSubmit (not ...Submitted).
        "UserPromptSubmit" | "userPromptSubmitted" => EventKind::UserPrompt,
        "SessionStart" | "sessionStart" => EventKind::SessionStart,
        "PreToolUse" | "preToolUse" => EventKind::PreTool,
        "PostToolUse" | "postToolUse" | "PostToolUseFailure" | "postToolUseFailure" => {
            EventKind::PostTool
        }
        // agentStop's PascalCase alias is Stop.
        "Stop" | "agentStop" => EventKind::Stop,
        "SessionEnd" | "sessionEnd" => EventKind::SessionEnd,
        _ => return None,
    };
    let tool_name = str_field(input, "tool_name")
        .or_else(|| str_field(input, "toolName"))
        .unwrap_or_default();
    let tool = match kind {
        EventKind::PreTool | EventKind::PostTool => Some(copilot_tool_action(input, &tool_name)),
        _ => None,
    };
    Some(HookEvent {
        kind,
        session_id: str_field(input, "session_id").or_else(|| str_field(input, "sessionId"))?,
        cwd: str_field(input, "cwd"),
        prompt: str_field(input, "prompt"),
        stop_hook_active: false,
        tool,
    })
}

fn copilot_tool_action(input: &Value, tool_name: &str) -> ToolAction {
    // Arguments live under tool_input (snake_case format) or toolArgs
    // (camelCase) — and toolArgs may arrive as a JSON-encoded STRING
    // (documented gotcha). Normalize to an object first.
    let args_obj: Option<Value> = ["tool_input", "toolArgs"].iter().find_map(|root| {
        let v = input.get(*root)?;
        if v.is_object() {
            Some(v.clone())
        } else if let Some(s) = v.as_str() {
            serde_json::from_str(s).ok()
        } else {
            None
        }
    });
    let arg = |keys: &[&str]| -> Option<String> {
        let obj = args_obj.as_ref()?;
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_str))
            .map(str::to_string)
    };
    // postToolUseFailure carries no exit code — only a top-level `error`
    // string. Without this, response_exit_code returns 0 and a failed
    // command takes the success path (skipping error capture, and letting
    // a failed `git commit` capture the *previous* HEAD as a success).
    let failed = input.get("error").is_some();
    match tool_name {
        "bash" | "powershell" => ToolAction::Shell {
            command: arg(&["command", "cmd"]).unwrap_or_default(),
            exit_code: if failed { 1 } else { response_exit_code(input) },
            stdout: copilot_tool_result_text(input),
            stderr: String::new(),
        },
        "edit" | "create" | "str_replace_editor" | "apply_patch" => {
            match arg(&["path", "file_path", "filePath"]) {
                Some(path) => {
                    let snippet = arg(&["new_str", "content", "new_string"]);
                    ToolAction::FileEdit {
                        path,
                        replaced: replaced(arg(&["old_str", "old_string"]), snippet.as_ref()),
                        snippet,
                    }
                }
                None => ToolAction::Other,
            }
        }
        "view" => match arg(&["path", "file_path", "filePath"]) {
            Some(path) => ToolAction::FileRead {
                path,
                offset: 1,
                limit: 2000,
            },
            None => ToolAction::Other,
        },
        "update_todo" => ToolAction::Todo {
            completed_count: args_obj
                .as_ref()
                .and_then(|o| o.get("todos"))
                .and_then(Value::as_array)
                .map(|todos| {
                    todos
                        .iter()
                        .filter(|t| t.get("status").and_then(Value::as_str) == Some("completed"))
                        .count() as i64
                })
                .unwrap_or(0),
        },
        _ => ToolAction::Other,
    }
}

/// Copilot's tool result: `tool_result.text_result_for_llm` (snake_case)
/// or `toolResult.textResultForLlm` (camelCase).
fn copilot_tool_result_text(input: &Value) -> String {
    nested_str(input, &["tool_result", "text_result_for_llm"])
        .or_else(|| nested_str(input, &["toolResult", "textResultForLlm"]))
        // postToolUseFailure carries a plain error string instead.
        .or_else(|| str_field(input, "error"))
        .unwrap_or_default()
}

/// Factory Droid: byte-for-byte the Claude Code hooks contract
/// (snake_case stdin, hookSpecificOutput stdout, exit-2 blocks) with
/// Droid's own tool names — per docs.factory.ai/reference/hooks-reference.
fn parse_droid(input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    let mut ev = parse_claude(input, event_override)?;
    if matches!(ev.kind, EventKind::PreTool | EventKind::PostTool) {
        let tool_name = str_field(input, "tool_name").unwrap_or_default();
        ev.tool = Some(droid_tool_action(input, &tool_name));
    }
    Some(ev)
}

fn droid_tool_action(input: &Value, tool_name: &str) -> ToolAction {
    match tool_name {
        // Droid's shell tool is Execute (not Bash).
        "Execute" => ToolAction::Shell {
            command: nested_str(input, &["tool_input", "command"]).unwrap_or_default(),
            exit_code: response_exit_code(input),
            stdout: response_str(input, &["stdout", "output"]),
            stderr: response_str(input, &["stderr"]),
        },
        // File writes: Create (file_path + content), Edit, ApplyPatch.
        "Create" | "Edit" | "ApplyPatch" => {
            match nested_str(input, &["tool_input", "file_path"])
                .or_else(|| nested_str(input, &["tool_input", "path"]))
            {
                Some(path) => {
                    let snippet = nested_str(input, &["tool_input", "new_string"])
                        .or_else(|| nested_str(input, &["tool_input", "content"]));
                    let old = nested_str(input, &["tool_input", "old_string"]);
                    ToolAction::FileEdit {
                        path,
                        replaced: replaced(old, snippet.as_ref()),
                        snippet,
                    }
                }
                None => ToolAction::Other,
            }
        }
        // Read + TodoWrite share Claude's shapes.
        "Read" | "TodoWrite" => claude_tool_action(input, tool_name),
        _ => ToolAction::Other,
    }
}

/// Qwen Code (and the legacy Gemini CLI it forked): settings.json hooks,
/// snake_case stdin with `hook_event_name`, hookSpecificOutput responses,
/// exit 2 blocks. Qwen kept the Claude-style event spellings; the legacy
/// Gemini names (BeforeTool/AfterTool/BeforeAgent/AfterAgent) are accepted
/// as aliases. Tool names are Gemini-lineage snake_case canonicals.
fn parse_gemini(input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    let raw_event = event_override
        .map(str::to_string)
        .or_else(|| str_field(input, "hook_event_name"))?;
    let kind = match raw_event.as_str() {
        "SessionStart" => EventKind::SessionStart,
        "SessionEnd" => EventKind::SessionEnd,
        "UserPromptSubmit" | "BeforeAgent" => EventKind::UserPrompt,
        "PreToolUse" | "BeforeTool" => EventKind::PreTool,
        "PostToolUse" | "PostToolUseFailure" | "AfterTool" => EventKind::PostTool,
        "Stop" | "AfterAgent" => EventKind::Stop,
        _ => return None,
    };
    let tool_name = str_field(input, "tool_name").unwrap_or_default();
    let tool = match kind {
        EventKind::PreTool | EventKind::PostTool => Some(gemini_tool_action(input, &tool_name)),
        _ => None,
    };
    Some(HookEvent {
        kind,
        session_id: str_field(input, "session_id")?,
        cwd: str_field(input, "cwd"),
        prompt: str_field(input, "prompt"),
        stop_hook_active: input
            .get("stop_hook_active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tool,
    })
}

fn gemini_tool_action(input: &Value, tool_name: &str) -> ToolAction {
    match tool_name {
        "run_shell_command" => ToolAction::Shell {
            command: nested_str(input, &["tool_input", "command"]).unwrap_or_default(),
            exit_code: response_exit_code(input),
            stdout: response_str(input, &["stdout", "output", "result"]),
            stderr: response_str(input, &["stderr"]),
        },
        // `replace` is the legacy alias Qwen canonicalizes to `edit`.
        "write_file" | "edit" | "replace" => {
            match nested_str(input, &["tool_input", "file_path"])
                .or_else(|| nested_str(input, &["tool_input", "path"]))
            {
                Some(path) => {
                    let snippet = nested_str(input, &["tool_input", "content"])
                        .or_else(|| nested_str(input, &["tool_input", "new_string"]));
                    let old = nested_str(input, &["tool_input", "old_string"]);
                    ToolAction::FileEdit {
                        path,
                        replaced: replaced(old, snippet.as_ref()),
                        snippet,
                    }
                }
                None => ToolAction::Other,
            }
        }
        "read_file" => match nested_str(input, &["tool_input", "file_path"])
            .or_else(|| nested_str(input, &["tool_input", "path"]))
        {
            Some(path) => ToolAction::FileRead {
                path,
                offset: nested_i64(input, &["tool_input", "offset"]).unwrap_or(1),
                limit: nested_i64(input, &["tool_input", "limit"]).unwrap_or(2000),
            },
            None => ToolAction::Other,
        },
        // Qwen's todo tool (Gemini legacy: write_todos).
        "todo_write" | "write_todos" => ToolAction::Todo {
            completed_count: input
                .get("tool_input")
                .and_then(|t| t.get("todos"))
                .and_then(Value::as_array)
                .map(|todos| {
                    todos
                        .iter()
                        .filter(|t| t.get("status").and_then(Value::as_str) == Some("completed"))
                        .count() as i64
                })
                .unwrap_or(0),
        },
        _ => ToolAction::Other,
    }
}

/// Antigravity CLI (`agy`): the payload carries NO event name — the config
/// writer passes `--event <name>` per registration. camelCase fields;
/// session identity is `conversationId`, the workspace root is
/// `workspacePaths[0]`; tool args use PascalCase keys (Windsurf lineage).
fn parse_antigravity(input: &Value, event_override: Option<&str>) -> Option<HookEvent> {
    let kind = match event_override? {
        "PreInvocation" => EventKind::PreModel,
        "PreToolUse" => EventKind::PreTool,
        "PostToolUse" => EventKind::PostTool,
        "Stop" => EventKind::Stop,
        _ => return None,
    };
    let tool = match kind {
        EventKind::PreTool => Some(antigravity_tool_action(input)),
        // PostToolUse carries only stepIdx + an optional error string — no
        // toolCall or output. Surface a failure so error capture still runs.
        EventKind::PostTool => Some(match str_field(input, "error") {
            Some(err) => ToolAction::Shell {
                command: String::new(),
                exit_code: 1,
                stdout: err,
                stderr: String::new(),
            },
            None => ToolAction::Other,
        }),
        _ => None,
    };
    Some(HookEvent {
        kind,
        session_id: str_field(input, "conversationId")?,
        cwd: input
            .get("workspacePaths")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(str::to_string),
        prompt: None,
        stop_hook_active: false,
        tool,
    })
}

fn antigravity_tool_action(input: &Value) -> ToolAction {
    let name = nested_str(input, &["toolCall", "name"]).unwrap_or_default();
    let arg = |keys: &[&str]| -> Option<String> {
        let args = input.get("toolCall")?.get("args")?;
        keys.iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .map(str::to_string)
    };
    match name.as_str() {
        "run_command" => ToolAction::Shell {
            command: arg(&["CommandLine", "Command"]).unwrap_or_default(),
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        },
        // File-write arg keys are not documented; try the plausible
        // PascalCase spellings and degrade to Other.
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" => {
            match arg(&["TargetFile", "AbsolutePath", "FilePath", "Path", "File"]) {
                Some(path) => {
                    let new = arg(&["ReplacementContent"]);
                    ToolAction::FileEdit {
                        path,
                        replaced: replaced(arg(&["TargetContent"]), new.as_ref()),
                        snippet: arg(&[
                            "CodeContent",
                            "Content",
                            "ReplacementContent",
                            "TargetContent",
                        ]),
                    }
                }
                None => ToolAction::Other,
            }
        }
        "view_file" => match arg(&["TargetFile", "AbsolutePath", "FilePath", "Path", "File"]) {
            Some(path) => ToolAction::FileRead {
                path,
                offset: 1,
                limit: 2000,
            },
            None => ToolAction::Other,
        },
        _ => ToolAction::Other,
    }
}

/// Extract a flat command string from a shell tool's input, tolerating
/// both a plain string and an argv array (Codex uses `command: [..]`).
fn shell_command_from(input: &Value) -> String {
    let ti = input.get("tool_input");
    if let Some(cmd) = ti.and_then(|t| t.get("command")) {
        if let Some(s) = cmd.as_str() {
            return s.to_string();
        }
        if let Some(arr) = cmd.as_array() {
            return arr
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    String::new()
}

/// First file path named by an apply_patch body
/// (`*** Update File: src/x.rs` / `*** Add File: ...`).
fn first_patch_path(patch: &str) -> Option<String> {
    for line in patch.lines() {
        for marker in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
            if let Some(rest) = line.strip_prefix(marker) {
                let p = rest.trim();
                if !p.is_empty() {
                    return Some(p.to_string());
                }
            }
        }
    }
    None
}

/// The one piece an edit replaces, if it says what was there before.
fn replaced(old: Option<String>, new: Option<&String>) -> Vec<(String, String)> {
    let new = new.cloned().unwrap_or_default();
    old.map(|old| (old, new)).into_iter().collect()
}

/// What an apply_patch body replaces in the first file it names, hunk by hunk.
/// Empty if it adds or deletes that file.
fn replaced_by_patch(patch: &str) -> Vec<(String, String)> {
    let mut hunks: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    let mut is_in_file = false;
    for line in patch.lines() {
        if line.starts_with("*** End of File") || line.starts_with("*** Move to: ") {
            continue;
        }
        if line.starts_with("*** ") {
            if is_in_file || line.starts_with("*** Add") || line.starts_with("*** Delete") {
                break;
            }
            is_in_file = line.starts_with("*** Update File: ");
            continue;
        }
        if !is_in_file {
            continue;
        }
        if line.starts_with("@@") || hunks.is_empty() {
            hunks.push(Default::default());
        }
        let Some((old, new)) = hunks.last_mut().filter(|_| !line.starts_with("@@")) else {
            continue;
        };
        if let Some(text) = line.strip_prefix('-') {
            old.push(text);
        } else if let Some(text) = line.strip_prefix('+') {
            new.push(text);
        } else {
            // An empty line may come without the space that marks context.
            let text = line.strip_prefix(' ').unwrap_or(line);
            old.push(text);
            new.push(text);
        }
    }
    hunks
        .into_iter()
        .map(|(old, new)| (old.join("\n"), new.join("\n")))
        .collect()
}

// ── The brain ────────────────────────────────────────────────────────

/// The variable a hook's lookup child gets: when, in milliseconds since
/// the epoch, the hook must be done. The child does not send its command to
/// the daemon (the hook did), and waits for a lease only until then.
pub(crate) const HOOK_DEADLINE_ENV: &str = "AXIL_HOOK_DEADLINE_MS";

/// In a hook's lookup child: how long until the hook must be done.
#[cfg_attr(not(unix), allow(dead_code))] // read where a daemon may run
pub(crate) fn hook_time_left() -> Option<Duration> {
    let until: u64 = std::env::var(HOOK_DEADLINE_ENV).ok()?.parse().ok()?;
    Some(Duration::from_millis(until.saturating_sub(epoch_ms())))
}

/// Whether this process runs under a hook's deadline: a hook's lookup,
/// killed when the hook's time runs out. Such a process never converts a
/// legacy table index or repairs a file not closed cleanly
/// ([`axil_core::storage::defer_table_index_conversion`]).
pub(crate) fn defers_table_index_conversion() -> bool {
    hook_time_left().is_some()
}

/// How much of its time a hook that waits for a drainer keeps for its
/// lookups ([`HookCtx::wait_for_drainer`]).
const LOOKUP_RESERVE: Duration = Duration::from_secs(3);

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// How long a hook for `kind` may take: a margin inside the shortest
/// timeout `axil install` gives the event in any harness (3 s for a
/// prompt, 5 s for some post-tool matchers and Claude's session end, 10 s
/// for a session start or pre-tool, 15 s for a stop), so the hook prints
/// what it has before the harness kills it.
fn hook_budget(kind: EventKind) -> Duration {
    match kind {
        EventKind::UserPrompt => Duration::from_millis(2500),
        EventKind::PostTool | EventKind::SessionEnd => Duration::from_secs(4),
        EventKind::SessionStart | EventKind::PreTool | EventKind::PreModel => {
            Duration::from_secs(9)
        }
        EventKind::Stop => Duration::from_secs(14),
    }
}

struct HookCtx {
    dialect: Dialect,
    event: HookEvent,
    /// When the hook must be done ([`hook_budget`]).
    until: Instant,
    sid: String,
    project_dir: PathBuf,
    exe: PathBuf,
    db: Option<PathBuf>,
    tmp: PathBuf,
    files: SessionFiles,
    /// Whether this hook left converting the database's table index to a
    /// drainer, once asked ([`HookCtx::table_index_left_to_drainer`]).
    table_index_left: std::sync::OnceLock<bool>,
}

/// One session's state: `axil-session-<sid>.<suffix>` files in the temp
/// dir. They live for the whole session, not one turn, and are removed when
/// the session is closed.
struct SessionFiles {
    tmp: PathBuf,
    sid: String,
}

impl SessionFiles {
    fn path(&self, suffix: &str) -> PathBuf {
        self.tmp
            .join(format!("axil-session-{}.{}", self.sid, suffix))
    }

    fn prefix(&self) -> String {
        format!("axil-session-{}.", self.sid)
    }

    fn own(&self) -> Vec<PathBuf> {
        let prefix = self.prefix();
        std::fs::read_dir(&self.tmp)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().starts_with(prefix.as_str()))
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Sweep every per-session temp file, including the one-per-file/query
    /// sentinel files (`.recalled-<hash>`, `.searched-<hash>`, …).
    fn cleanup(&self) {
        for path in self.own() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Seconds since any of this session's files last changed.
    fn idle_secs(&self) -> u64 {
        self.own()
            .iter()
            .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
            .filter_map(|t| t.elapsed().ok())
            .map(|d| d.as_secs())
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Lines of the edit manifest (one per edit, repeats included).
    fn manifest_lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("manifest"))
            .map(|m| {
                m.lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// When a file was last edited: only the edit log writes the manifest.
    fn last_edit_at(&self) -> Option<String> {
        let at = std::fs::metadata(self.path("manifest"))
            .and_then(|m| m.modified())
            .ok()?;
        Some(chrono::DateTime::<chrono::Utc>::from(at).to_rfc3339())
    }

    /// A line-count mark into the manifest (`turn`, `flushed`).
    fn mark(&self, name: &str) -> usize {
        std::fs::read_to_string(self.path(name))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
    }

    fn set_mark(&self, name: &str, lines: usize) {
        let _ = std::fs::write(self.path(name), lines.to_string());
    }
}

impl HookCtx {
    fn new(dialect: Dialect, event: HookEvent) -> Option<Self> {
        let until = Instant::now() + hook_budget(event.kind);
        let sid = sanitize_id(&event.session_id);
        if sid.is_empty() {
            return None;
        }
        let project_dir = project_dir_env_var(dialect)
            .and_then(std::env::var_os)
            .map(PathBuf::from)
            .or_else(|| event.cwd.clone().map(PathBuf::from))
            .or_else(|| std::env::current_dir().ok())?;
        let exe = std::env::current_exe().ok()?;
        let db = find_db(&project_dir);
        let tmp = std::env::temp_dir();
        let files = SessionFiles {
            tmp: tmp.clone(),
            sid: sid.clone(),
        };
        Some(Self {
            dialect,
            event,
            until,
            sid,
            project_dir,
            exe,
            db,
            tmp,
            files,
            table_index_left: std::sync::OnceLock::new(),
        })
    }

    fn dispatch(&self) -> Result<()> {
        match self.event.kind {
            EventKind::UserPrompt => self.on_user_prompt(),
            EventKind::SessionStart => {
                // A real session-start event (also after a compaction or
                // /clear, when the boot is worth re-injecting): mark booted
                // so the first-pre-tool emulation never double-boots.
                let _ = std::fs::write(self.sfile("booted"), "");
                // The model starts over (a new session, or the context was
                // compacted or cleared), so nothing injected before is
                // still in front of it: every record, file and search may
                // be injected again.
                self.forget_injections();
                self.start_session();
                self.boot_push();
                // No boot without lookups: leave it to the session's first
                // tool call.
                if self.lookups_left_out() {
                    let _ = std::fs::remove_file(self.sfile("booted"));
                }
                Ok(())
            }
            EventKind::PreModel => self.on_pre_model(),
            EventKind::PreTool => self.on_pre_tool(),
            EventKind::PostTool => self.on_post_tool(),
            EventKind::Stop => self.on_stop(),
            EventKind::SessionEnd => self.on_session_end(),
        }
    }

    // ── Dialect-shaped output ─────────────────────────────────────────

    /// Inject context the model will see.
    ///
    /// Claude/Codex/Droid/Qwen share `hookSpecificOutput.additionalContext`
    /// with `hookEventName` required to equal the event (Codex validates it
    /// against a const). Copilot takes a root-level `additionalContext` on
    /// a single line. Antigravity has NO context channel on tool events —
    /// text is queued and flushed as an `injectSteps` ephemeral message on
    /// the next PreInvocation.
    fn emit_context(&self, ctx: &str) {
        match self.dialect {
            Dialect::Copilot => {
                println!("{}", json!({ "additionalContext": ctx }));
            }
            Dialect::Antigravity => {
                append_line(&self.sfile("pending"), ctx);
                append_line(&self.sfile("pending"), "");
            }
            // Everything else (Claude/Codex/Droid/Qwen) shares the
            // hookSpecificOutput.additionalContext channel. Note: we do NOT
            // attach a `permissionDecision` on Qwen's PreToolUse — emitting
            // `allow` there would auto-approve the very tool the memory hook
            // is annotating, bypassing the user's confirmation gate.
            // Omitting it leaves the normal permission flow untouched.
            _ => {
                println!(
                    "{}",
                    json!({
                        "hookSpecificOutput": {
                            "hookEventName": claude_event_name(self.event.kind),
                            "additionalContext": ctx,
                        }
                    })
                );
            }
        }
    }

    /// Block a stop, demanding a narrative store first.
    /// `{"decision":"block","reason"}` is documented for Claude, Codex,
    /// Droid, Copilot, and Qwen; Antigravity spells it
    /// `{"decision":"continue"}` — "continue working", not "stop".
    fn emit_stop_block(&self, reason: &str) {
        let decision = if self.dialect == Dialect::Antigravity {
            "continue"
        } else {
            "block"
        };
        println!("{}", json!({"decision": decision, "reason": reason}));
    }

    // ── Session temp files ────────────────────────────────────────────

    fn sfile(&self, suffix: &str) -> PathBuf {
        self.files.path(suffix)
    }

    /// Claim a one-shot sentinel. `create_new` is atomic, so of two hooks
    /// racing for the same first call exactly one gets `true`.
    fn claim(&self, suffix: &str) -> bool {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.sfile(suffix))
            .is_ok()
    }

    /// Previous-session manifest, scoped per project so one repo's edited
    /// files never seed another repo's boot `--files`. Deliberately NOT
    /// prefixed `axil-session-<sid>.` so `cleanup_session_files` leaves it
    /// in place for the next session.
    fn prev_manifest(&self) -> PathBuf {
        let scope = fnv1a(&self.project_dir.to_string_lossy());
        self.tmp.join(format!("axil-prev-{scope}.manifest"))
    }

    fn log_problem(&self, line: &str) {
        let path = self.sfile("problems");
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() >= PROBLEMS_MAX_BYTES {
                return;
            }
        }
        append_line(&path, line);
    }

    // ── Injected-record dedup ─────────────────────────────────────────
    // `<sid>.injected` holds the record ids this session's prompt and
    // pre-tool hooks have injected, one per line. Every change to it runs
    // under an OS lock on `<sid>.injected.lock`, so trimming the list never
    // drops an id a parallel hook appended meanwhile. Reads take no lock: a
    // read racing a write can at worst inject a record twice.

    fn injected_ids(&self) -> HashSet<String> {
        std::fs::read_to_string(self.sfile("injected"))
            .map(|s| {
                s.lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Run `f` holding the session's lock on its injected-id list. The OS
    /// releases the lock when the file closes, also when a hook is killed.
    /// A filesystem that refuses the lock still runs `f`, unserialized.
    fn with_injected_lock<T>(&self, f: impl FnOnce() -> T) -> T {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.sfile("injected.lock"));
        let _held = lock.as_ref().ok().filter(|file| file.lock().is_ok());
        f()
    }

    /// Remember `ids` as injected, keeping the file at most
    /// [`INJECTED_IDS_MAX`] ids long.
    fn note_injected(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let path = self.sfile("injected");
        self.with_injected_lock(|| {
            append_line(&path, &ids.join("\n"));
            let Ok(all) = std::fs::read_to_string(&path) else {
                return;
            };
            let lines: Vec<&str> = all.lines().filter(|l| !l.is_empty()).collect();
            if lines.len() > INJECTED_IDS_MAX {
                let keep = &lines[lines.len() - INJECTED_IDS_MAX / 2..];
                let tmp = self.sfile("injected.tmp");
                if std::fs::write(&tmp, keep.join("\n") + "\n").is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        });
    }

    /// Forget everything this session injected: the record ids, and the
    /// per-file and per-search sentinels that let a file's memories or a
    /// search's hits be injected only once.
    fn forget_injections(&self) {
        self.with_injected_lock(|| {
            let _ = std::fs::remove_file(self.sfile("injected"));
        });
        let prefix = self.files.prefix();
        for path in self.files.own() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let suffix = name
                .as_deref()
                .and_then(|n| n.strip_prefix(prefix.as_str()));
            if suffix.is_some_and(|s| s.starts_with("recalled-") || s.starts_with("searched-")) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    // ── Heartbeat counters ────────────────────────────────────────────
    // One line per event in `<sid>.events` (`tools`, `recalls`, `stores`,
    // `errors`). A short append is a single write, so hooks running in
    // parallel never lose a count, as a read-modify-write file did.

    fn bump_count(&self, key: &str) {
        append_line(&self.sfile("events"), key);
    }

    fn read_count(&self, key: &str) -> i64 {
        std::fs::read_to_string(self.sfile("events"))
            .map(|s| s.lines().filter(|l| *l == key).count() as i64)
            .unwrap_or(0)
    }

    fn counts_compact(&self) -> String {
        format!(
            "{}s ∙ {}r ∙ {}t",
            self.read_count("stores"),
            self.read_count("recalls"),
            self.read_count("tools")
        )
    }

    // ── Child-process helpers (the brain shells out to its own binary) ─

    /// The brain's own binary for a lookup, with the slow-query log off:
    /// logging a slow read is a write, and a hook's reads must not write
    /// under the harness's kill timeout. The one exception is the graph's
    /// first read after an older binary wrote edges, which brings its
    /// adjacency tables up to date in commits a kill can't leave half done
    /// (see `GraphEngine::prepare` in axil-graph). Converting a table index
    /// left in the legacy layout is not one: it is a single commit that
    /// takes seconds on a large file, so no lookup runs while a file needs
    /// it ([`HookCtx::table_index_left_to_drainer`]), and a lookup's own
    /// open refuses to convert one ([`defers_table_index_conversion`]).
    fn axil_cmd(&self) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.env("AXIL_SLOW_QUERY_LOG", "0");
        cmd
    }

    /// Run an axil lookup against the resolved DB; Some(stdout) on success.
    /// The database's daemon runs it when one does; otherwise a child does,
    /// killed when the hook's budget runs out. Child stderr is discarded —
    /// hook noise must not leak. Writes go through [`HookCtx::enqueue`]
    /// instead.
    fn axil_db_out(&self, args: &[&str]) -> Option<String> {
        let db = self.db.as_ref()?;
        let left = self.until.checked_duration_since(Instant::now())?;
        #[cfg(unix)]
        if let Some(answered) = crate::daemon::client::forward_lookup(db, args, self.until) {
            return answered;
        }
        if self.table_index_left_to_drainer(db) {
            return None;
        }
        let deadline_ms = epoch_ms().saturating_add(u64::try_from(left.as_millis()).unwrap_or(0));
        run_capture_until(
            self.axil_cmd()
                .env(HOOK_DEADLINE_ENV, deadline_ms.to_string())
                .arg("--db")
                .arg(db)
                .args(args)
                .stdin(Stdio::null()),
            self.until,
        )
    }

    /// Whether this hook leaves its lookups out, for a drainer to convert
    /// the database's table index or repair the file first. A lookup's
    /// writable open would do either, and both take seconds on a large file:
    /// the hook kills the lookup when its time runs out, and the next hook
    /// would start over. So the first lookup that finds the table index in
    /// the legacy layout, or the file not closed cleanly, starts a drainer,
    /// which no time limit bounds and which opens the file before it runs
    /// any queued write ([`convert_table_index`]). A hook with time to spare
    /// (session start, stop) waits for it and then looks up as usual; any
    /// other runs no lookup this time, and notes that in the session's
    /// problems. Writes a hook queues are not affected: the drainer runs
    /// them after the conversion.
    ///
    /// Asked once per hook, through a read-only open that writes nothing and
    /// never asks a daemon to let go. A file that can't be opened that way
    /// for another reason (held by a writer, missing) is looked up as
    /// before: the lookup's own open refuses to convert a legacy table index
    /// or repair the file ([`defers_table_index_conversion`]), so an older
    /// build's process holding the file costs a lookup, not a conversion or
    /// a repair under the budget.
    fn table_index_left_to_drainer(&self, db: &Path) -> bool {
        *self.table_index_left.get_or_init(|| {
            match axil_core::Storage::table_index_state(db) {
                Ok(TableIndexState::Legacy | TableIndexState::Unclean) => {}
                _ => return false,
            }
            spawn_drainer(&self.exe, db, &self.project_dir);
            if self.wait_for_drainer(db) {
                return false;
            }
            let event = json!({
                "kind": "lookups_skipped",
                "reason": "the drainer was converting the table index or repairing the database",
                "event": claude_event_name(self.event.kind),
                "at": now_iso(),
            });
            self.log_problem(&event.to_string());
            true
        })
    }

    /// For a hook with time to spare, wait until a drainer has left the
    /// table index keyed, keeping [`LOOKUP_RESERVE`] of the hook's time for
    /// its lookups. Whether it did.
    fn wait_for_drainer(&self, db: &Path) -> bool {
        if !matches!(self.event.kind, EventKind::SessionStart | EventKind::Stop) {
            return false;
        }
        let Some(stop) = self.until.checked_sub(LOOKUP_RESERVE) else {
            return false;
        };
        while Instant::now() < stop {
            std::thread::sleep(Duration::from_millis(50));
            if matches!(
                axil_core::Storage::table_index_state(db),
                Ok(TableIndexState::Keyed)
            ) {
                return true;
            }
        }
        false
    }

    /// Whether this hook left its lookups out ([`HookCtx::table_index_left_to_drainer`]).
    fn lookups_left_out(&self) -> bool {
        self.table_index_left.get() == Some(&true)
    }

    /// Spawn an axil subcommand with ALL stdio detached (null) and don't
    /// wait — for opportunistic background work whose output we don't need.
    /// Crucially, null stdout means the child never inherits the agent's
    /// hook pipe, so the agent's turn never blocks waiting on it.
    fn spawn_fire_and_forget(&self, args: &[&str]) {
        let Some(db) = self.db.as_ref() else { return };
        let mut cmd = Command::new(&self.exe);
        cmd.arg("--db")
            .arg(db)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        own_process_group(&mut cmd);
        let _ = cmd.spawn();
    }

    // ── Write queue ───────────────────────────────────────────────────

    /// Queue a database write and make sure something drains the queue: the
    /// database's daemon, poked, when it serves this process; else a drainer
    /// started here. False when there is no database or the job file can't
    /// be written.
    fn enqueue(&self, job: &Job) -> bool {
        let Some(db) = self.db.as_ref() else {
            return false;
        };
        #[cfg(unix)]
        let served = crate::daemon::client::queue_served(db);
        #[cfg(not(unix))]
        let served: Option<bool> = None;
        // Marked for this process's own drainer unless the daemon said it
        // serves this process: one that would not, one not asked
        // (`AXIL_DAEMON=off`) and one that did not answer in time all leave
        // the job to it.
        if !write_job(db, job, served != Some(true)) {
            return false;
        }
        #[cfg(unix)]
        if served == Some(true) && crate::daemon::client::poke(db) {
            return true;
        }
        spawn_drainer(&self.exe, db, &self.project_dir);
        true
    }

    // ── Session lifecycle ─────────────────────────────────────────────

    /// Record which project this session belongs to, and queue the close of
    /// this project's sessions that went quiet without a session-end event
    /// (a closed terminal, a crash) so their edits still reach `_sessions`.
    fn start_session(&self) {
        let project = self.project_dir.to_string_lossy().into_owned();
        let _ = std::fs::write(self.sfile("project"), &project);
        let Ok(entries) = std::fs::read_dir(&self.tmp) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(sid) = name
                .strip_prefix("axil-session-")
                .and_then(|rest| rest.strip_suffix(".project"))
            else {
                continue;
            };
            if sid == self.sid
                || std::fs::read_to_string(entry.path()).ok().as_deref() != Some(project.as_str())
            {
                continue;
            }
            let other = SessionFiles {
                tmp: self.tmp.clone(),
                sid: sid.to_string(),
            };
            if other.idle_secs() >= STALE_SESSION_SECS {
                self.flush_session(&other);
                other.cleanup();
            }
        }
    }

    /// Queue the close of everything a session recorded since its last
    /// flush: the `_sessions` row and its links, then worker, beliefs and
    /// session-heal, all run by the drainer. The snippet and problem logs
    /// are consumed; the manifest stays (the edit nudge counts it) with a
    /// mark past the flushed lines.
    fn flush_session(&self, files: &SessionFiles) {
        if self.db.is_none() {
            return;
        }
        let manifest = files.manifest_lines();
        let new_files: BTreeSet<String> = manifest
            .iter()
            .skip(files.mark("flushed"))
            .cloned()
            .collect();
        let problems = std::fs::read_to_string(files.path("problems"))
            .ok()
            .filter(|p| !p.trim().is_empty());
        if new_files.is_empty() && problems.is_none() {
            return;
        }
        let content = std::fs::read_to_string(files.path("content")).unwrap_or_default();
        let job = Job::CloseSession {
            session: files.sid.clone(),
            project_dir: self.project_dir.clone(),
            files: new_files.into_iter().collect(),
            content: truncate_utf8(&content, 4000).to_string(),
            problems,
            ended_at: now_iso(),
            last_edit_at: files.last_edit_at(),
        };
        if !self.enqueue(&job) {
            return;
        }
        files.set_mark("flushed", manifest.len());
        let _ = std::fs::remove_file(files.path("content"));
        let _ = std::fs::remove_file(files.path("problems"));
        if !manifest.is_empty() {
            // The next session's boot seeds `--files` from this.
            let _ = std::fs::copy(files.path("manifest"), self.prev_manifest());
        }
    }

    /// Whether the harness will send a session-end event. Without one
    /// (Codex, Antigravity, Claude Code projects installed before Axil
    /// registered it), the session is flushed at every Stop instead.
    fn has_session_end_event(&self) -> bool {
        match self.dialect {
            Dialect::Copilot | Dialect::Droid | Dialect::Gemini => true,
            Dialect::Codex | Dialect::Antigravity => false,
            // Only Claude Code itself sends SessionEnd, and it sets
            // CLAUDE_PROJECT_DIR for its hooks; other harnesses speaking this
            // dialect (the OpenCode plugin) don't.
            Dialect::Claude => {
                std::env::var_os("CLAUDE_PROJECT_DIR").is_some()
                    && claude_registers_session_end(&self.project_dir)
            }
        }
    }

    /// Count narrative records stored in the last hour, or `None` when the
    /// lookup failed (a busy database is not "nothing stored").
    fn count_recent_narrative(&self) -> Option<i64> {
        let out = self.axil_db_out(&["since", "1h"])?;
        let rows = serde_json::from_str::<Value>(out.trim()).ok()?;
        let rows = rows.as_array()?;
        Some(
            rows.iter()
                .filter(|r| {
                    r.get("table")
                        .and_then(Value::as_str)
                        .map(|t| NARRATIVE_TABLES.contains(&t))
                        .unwrap_or(false)
                })
                .count() as i64,
        )
    }

    /// True when HEAD has a commit within the last hour. Lets the Stop
    /// guard accept a fresh commit even when the async PostToolUse
    /// `commits` row hasn't landed yet (async-hook vs sync-Stop race).
    fn has_recent_git_commit(&self) -> bool {
        let Some(out) = run_capture(
            Command::new("git")
                .arg("-C")
                .arg(&self.project_dir)
                .args(["log", "-1", "--pretty=%ct"])
                .stdin(Stdio::null()),
        ) else {
            return false;
        };
        let Ok(commit_ts) = out.trim().parse::<i64>() else {
            return false;
        };
        chrono::Utc::now().timestamp() - commit_ts < 3600
    }

    /// `file_path` relative to the launch dir, or unchanged when it lies
    /// outside it.
    fn rel_path(&self, file_path: &str) -> String {
        let p = Path::new(file_path);
        let rel = p
            .strip_prefix(&self.project_dir)
            .map(|r| r.to_path_buf())
            .ok()
            .or_else(|| strip_resolved(p, &self.project_dir))
            .unwrap_or_else(|| p.to_path_buf());
        slash_path(&rel)
    }

    /// The Axil project the session's edits belong to: the directory holding
    /// the `.axil/` of the database this hook writes to. `find_db` walks up
    /// from the launch dir, so in a monorepo started from a subdirectory
    /// this sits above it. Without a database, the launch dir.
    fn project_root(&self) -> &Path {
        self.db
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .unwrap_or(&self.project_dir)
    }

    /// `file_path` as the session manifest records it: relative to
    /// [`Self::project_root`], with forward slashes. `None` when the edit is
    /// not this session's own work: outside the project (a scratch dir such
    /// as `/private/tmp`), in an agent worktree under `.claude/worktrees/`
    /// that the session does not itself run in, or a directory rather than a
    /// file (the project dir itself would be an empty line). Subagents report
    /// their edits under the parent's session id, so the first two arrive
    /// here. A relative path is taken as relative to the launch dir, which is
    /// where the harness runs.
    fn manifest_path(&self, file_path: &str) -> Option<String> {
        let root = normalize_lexically(self.project_root());
        let launch = normalize_lexically(&self.project_dir);
        let path = normalize_lexically(&launch.join(file_path));
        let rel = path
            .strip_prefix(&root)
            .map(Path::to_path_buf)
            .ok()
            .or_else(|| strip_resolved(&path, &root))?;
        if rel.as_os_str().is_empty() || path.is_dir() || in_foreign_worktree(&rel, &root, &launch)
        {
            return None;
        }
        Some(slash_path(&rel))
    }

    // ── User prompt: inject <context> block from recall ──────────────
    // Runs on every user prompt; must stay under ~2s wall-clock, so the
    // recall carries its own deadline.
    fn on_user_prompt(&self) -> Result<()> {
        // Copilot ignores userPromptSubmitted output entirely (documented:
        // "Output processed: No") — don't burn the recall latency there.
        if self.dialect == Dialect::Copilot {
            return Ok(());
        }
        let Some(prompt) = self.event.prompt.as_deref() else {
            return Ok(());
        };
        // Trivially short prompts (acks, confirmations) — no useful recall.
        if prompt.chars().count() < 8 {
            return Ok(());
        }
        if let Some(ctx) = self.axil_db_out(&[
            "recall",
            prompt,
            "--recall-format",
            "context-block",
            "--budget",
            "2000",
            "--timeout-ms",
            "1800",
            "--top-k",
            "5",
        ]) {
            if ctx.trim().is_empty() {
                return Ok(());
            }
            let Some((ctx, fresh)) = unseen_context_block(&ctx, &self.injected_ids()) else {
                return Ok(());
            };
            match self.dialect {
                // Claude and Droid document raw prompt-hook stdout being
                // added to context directly.
                Dialect::Claude | Dialect::Droid => print!("{ctx}"),
                // Codex documents only the JSON channel for this event.
                _ => self.emit_context(&ctx),
            }
            self.note_injected(&fresh);
        }
        Ok(())
    }

    // ── Pre-tool ──────────────────────────────────────────────────────

    fn on_pre_tool(&self) -> Result<()> {
        self.bump_count("tools");

        // Installs without a session-start event (older Claude Code
        // installs, some dialects) boot on the session's first tool call.
        // A real SessionStart already wrote the sentinel in dispatch().
        if self.claim("booted") {
            self.start_session();
            self.boot_push();
            // No boot without lookups: the next tool call tries again.
            if self.lookups_left_out() {
                let _ = std::fs::remove_file(self.sfile("booted"));
            }
            // Fall through: if the session's first tool is a file edit the
            // file-recall context must still be injected below.
        }

        // Antigravity surfaces file edits ONLY at PreToolUse (its
        // PostToolUse payload carries no toolCall), so record the manifest
        // here — otherwise on_stop sees no manifest and skips the entire
        // session-close pipeline for this dialect. Other dialects log at
        // PostToolUse, once the edit has actually happened.
        if self.dialect == Dialect::Antigravity {
            if let Some(ToolAction::FileEdit { path, snippet, .. }) = &self.event.tool {
                let _ = self.post_edit_log(path, snippet.as_deref());
            }
        }

        match &self.event.tool {
            Some(ToolAction::FileEdit { path, replaced, .. }) => {
                self.pre_edit_context(path, replaced)
            }
            Some(ToolAction::Shell { command, .. }) => self.pre_shell_search_gate(command),
            _ => Ok(()),
        }
    }

    /// Produce the boot context text (and fire the opportunistic background
    /// refreshes). The banner goes straight to stderr; how the boot text
    /// reaches the model is the caller's dialect-specific concern.
    fn boot_context_text(&self) -> Option<String> {
        self.db.as_ref()?;
        // Context-aware boot flags from the previous session's manifest.
        let mut args: Vec<String> = vec![
            "boot".into(),
            "--boot-format".into(),
            "narrative".into(),
            "--budget".into(),
            "800".into(),
        ];
        if let Ok(prev) = std::fs::read_to_string(self.prev_manifest()) {
            let files: Vec<&str> = prev
                .lines()
                .filter(|l| !l.is_empty())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(5)
                .collect();
            if !files.is_empty() {
                args.push("--files".into());
                args.push(files.join(","));
            }
        }

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let boot = self.axil_db_out(&arg_refs);

        // Opportunistic background refreshes — fire-and-forget with stdio
        // fully detached. These spawn their own detached workers; if the
        // hook CAPTURED their stdout (via .output()), the agent's hook
        // pipe would stay open until those grandchildren exit, hanging the
        // whole turn (observed with Antigravity's `agy`). Spawning with
        // null stdio and not waiting keeps the hook instant.
        self.spawn_fire_and_forget(&["scip", "refresh", "--if-stale", "--in-background", "--quiet"]);
        self.spawn_fire_and_forget(&["maintain", "--if-stale", "--in-background", "--quiet"]);

        boot.filter(|b| !b.trim().is_empty())
    }

    fn boot_push(&self) {
        if let Some(boot) = self.boot_context_text() {
            // A real session-start event supports context injection — use
            // it so the model (not just the terminal) sees the boot.
            if self.event.kind == EventKind::SessionStart {
                self.emit_context(&boot);
            } else {
                eprintln!("{boot}");
            }
        }
    }

    /// Antigravity's PreInvocation: fires before every model call and is
    /// that dialect's only context-injection channel. First fire carries
    /// the boot; every fire flushes context queued by the tool handlers.
    fn on_pre_model(&self) -> Result<()> {
        let mut chunks: Vec<String> = Vec::new();

        let booted = self.sfile("booted");
        if !booted.exists() {
            let _ = std::fs::write(&booted, "");
            if let Some(boot) = self.boot_context_text() {
                chunks.push(boot);
            }
            // No boot without lookups: the next model call tries again.
            if self.lookups_left_out() {
                let _ = std::fs::remove_file(&booted);
            }
        }

        let pending = self.sfile("pending");
        if let Ok(queued) = std::fs::read_to_string(&pending) {
            if !queued.trim().is_empty() {
                chunks.push(queued.trim_end().to_string());
            }
            let _ = std::fs::remove_file(&pending);
        }

        if !chunks.is_empty() {
            println!(
                "{}",
                json!({ "injectSteps": [{ "ephemeralMessage": chunks.join("\n\n") }] })
            );
        }
        Ok(())
    }

    /// The functions and types an edit is in, by the text of the file. The edit
    /// comes after this hook, so it still says what is going to be replaced.
    #[cfg(feature = "scip")]
    fn edited_symbols(&self, file_path: &str, replaced: &[(String, String)]) -> Vec<String> {
        if replaced.is_empty() {
            return Vec::new();
        }
        // An absolute path stays what it is.
        let source = std::fs::read_to_string(self.project_dir.join(file_path));
        axil_scip::edited_symbols(file_path, &source.unwrap_or_default(), replaced)
    }

    #[cfg(not(feature = "scip"))]
    fn edited_symbols(&self, _file_path: &str, _replaced: &[(String, String)]) -> Vec<String> {
        Vec::new()
    }

    /// Surface past memories BEFORE the agent edits a file, about the functions
    /// it is going to change and about the file, plus the 5-edit "have you
    /// stored anything?" nudge — combined into one hookSpecificOutput so they
    /// don't fight for stdout.
    fn pre_edit_context(&self, file_path: &str, replaced: &[(String, String)]) -> Result<()> {
        if is_skipped_path(file_path) || self.db.is_none() {
            return Ok(());
        }
        let rel = self.rel_path(file_path);

        // Sentinels: recall-for-file once per file and per function in it per
        // session. Many edits of one function shouldn't pay 50-200ms each.
        const MOST_LINES: usize = 3;
        let top_k = MOST_LINES.to_string();
        let sentinel = |what: &str| self.sfile(&format!("recalled-{}", fnv1a(what)));
        let of_symbol = |symbol: &str| sentinel(&format!("{rel}\n{symbol}"));
        let is_new_file = !sentinel(&rel).exists();
        let mut symbols = self.edited_symbols(file_path, replaced);
        symbols.retain(|symbol| !of_symbol(symbol).exists());
        let mut ctx = String::new();
        let mut pending_ids: Vec<String> = Vec::new();
        if is_new_file || !symbols.is_empty() {
            let mut args = vec!["recall-for-file", &rel, "--top-k", &top_k];
            for symbol in &symbols {
                args.extend(["--symbol", symbol]);
            }
            if !is_new_file {
                args.push("--only-symbols");
            }
            if let Some(out) = self.axil_db_out(&args) {
                let parsed = serde_json::from_str::<Value>(out.trim());
                // Only a lookup that ran marks them done; a failed one
                // (say, a busy database) is retried on the next edit. So is
                // one whose rows found no room: those about functions come
                // first, and may leave none for another function or the file.
                let ran = |v: &&Value| v["symbols_skipped"].is_null();
                let rows = parsed.as_ref().ok().filter(ran);
                if let Some(rows) = rows.and_then(|v| v["results"].as_array()) {
                    let about: Vec<&str> =
                        rows.iter().filter_map(|row| row["symbol"].as_str()).collect();
                    let had_room = about.len() < MOST_LINES;
                    if had_room {
                        let _ = std::fs::write(sentinel(&rel), "");
                    }
                    for symbol in &symbols {
                        if had_room || about.contains(&symbol.as_str()) {
                            let _ = std::fs::write(of_symbol(symbol), "");
                        }
                    }
                }
                if let Ok(v) = parsed {
                    let matches = v.get("matches").and_then(Value::as_i64).unwrap_or(0);
                    if matches > 0 {
                        let seen = self.injected_ids();
                        let mut fresh = Vec::new();
                        let summaries: Vec<String> = v
                            .get("results")
                            .and_then(Value::as_array)
                            .map(|rows| {
                                rows.iter()
                                    .filter_map(|row| {
                                        let id = row.get("id").and_then(Value::as_str);
                                        if id.is_some_and(|id| seen.contains(id)) {
                                            return None;
                                        }
                                        let line = file_memory_line(row)?;
                                        fresh.extend(id.map(str::to_string));
                                        Some(line)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !summaries.is_empty() {
                            let what = match is_new_file {
                                true => rel.clone(),
                                false => format!("what you are changing in {rel}"),
                            };
                            ctx = format!(
                                "📎 AXIL — past memories about {what} (read these before editing):\n{}",
                                summaries.join("\n")
                            );
                            pending_ids = fresh;
                        }
                    }
                }
            }
        }

        // 5-edit nudge: fires at every 5th edit with no narrative stored.
        if let Ok(manifest) = std::fs::read_to_string(self.sfile("manifest")) {
            let edit_count = manifest.lines().count();
            if edit_count >= 5 && edit_count % 5 == 0 && self.count_recent_narrative() == Some(0) {
                let nudge = format!(
                    "⚠️ AXIL — {edit_count} files edited this session, no {NARRATIVE_TABLES_TEXT} stored. \
                     Store inline (axil store …) or commit; don't batch at the end."
                );
                if ctx.is_empty() {
                    ctx = nudge;
                } else {
                    ctx = format!("{ctx}\n\n{nudge}");
                }
            }
        }

        if !ctx.is_empty() {
            self.emit_context(&ctx);
            self.note_injected(&pending_ids);
        }
        Ok(())
    }

    /// Pair broad repo search with Axil's own index: run code-search/fts
    /// first and inject the compact result; when no query is extractable
    /// and the session hasn't recalled yet, inject the gate reminder.
    fn pre_shell_search_gate(&self, cmd: &str) -> Result<()> {
        let (is_repo_search, mut query) = detect_repo_search(cmd);
        if !is_repo_search {
            return Ok(());
        }
        if query.chars().count() < 3 {
            query = String::new();
        }

        if query.is_empty() {
            if self.read_count("recalls") == 0 {
                let ctx = "⚠️ AXIL search gate — this session has not used Axil recall yet. Before broad repo discovery, run one of:\n  axil recall \"<what you need>\" --top-k 5\n  axil code-search \"<symbol/module/API>\" --top-k 5\n  axil fts \"<exact term>\" --limit 5\n\nThen open the files Axil returns and verify current code.";
                self.emit_context(ctx);
            }
            return Ok(());
        }
        if self.db.is_none() {
            return Ok(());
        }

        let mode = if is_code_like_query(&query) {
            "code-search"
        } else {
            "fts"
        };
        // One paired search per (mode, query) per session.
        let sentinel = self.sfile(&format!("searched-{}", fnv1a(&format!("{mode}:{query}"))));
        if sentinel.exists() {
            return Ok(());
        }

        let hits = if mode == "code-search" {
            self.axil_db_out(&[
                "code-search",
                &query,
                "--top-k",
                "3",
                "--json",
                "--format",
                "json",
            ])
        } else {
            self.axil_db_out(&["fts", &query, "--limit", "3", "--format", "table"])
        };
        // A search that ran is done for the session, hits or not; a failed one
        // (say, a busy database) is retried the next time.
        let Some(hits) = hits else {
            return Ok(());
        };
        let _ = std::fs::write(&sentinel, "");
        if is_empty_axil_output(&hits) {
            return Ok(());
        }
        let seen = self.injected_ids();
        let unseen = if mode == "code-search" {
            unseen_code_hits(&hits, &seen)
        } else {
            unseen_table_rows(&hits, &seen)
        };
        if let Some((hits, fresh)) = unseen {
            let ctx = format!(
                "📎 AXIL {mode}('{query}') — check this before spending tokens on repo-wide search:\n{hits}\n\nFor broad repo lookups, prefer 'axil {mode} <query>' first; use rg/grep after Axil points you at files or when verifying current text."
            );
            self.emit_context(&ctx);
            self.note_injected(&fresh);
        }
        Ok(())
    }

    // ── Post-tool ─────────────────────────────────────────────────────

    fn on_post_tool(&self) -> Result<()> {
        match &self.event.tool {
            Some(ToolAction::FileRead { path, offset, limit }) => {
                self.post_read_fallback_capture(path, *offset, *limit)
            }
            Some(ToolAction::FileEdit { path, snippet, .. }) => {
                self.post_edit_log(path, snippet.as_deref())
            }
            Some(ToolAction::Shell {
                command,
                exit_code,
                stdout,
                stderr,
            }) => self.post_shell(command, *exit_code, stdout, stderr),
            Some(ToolAction::Todo { completed_count }) => {
                if let Some(reminder) = self.todo_store_reminder(*completed_count) {
                    self.emit_context(reminder);
                }
                Ok(())
            }
            Some(ToolAction::TaskCompleted { task_id }) => {
                if let Some(reminder) = self.task_store_reminder(task_id) {
                    self.emit_context(reminder);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// After a Read that follows a recent empty recall/code-search/fts,
    /// attach a low-importance context row tying the missed query to the
    /// exact line range the agent opened — closing the miss→fallback loop.
    /// Rows carry `_origin: fallback_capture` and `_importance: 0.2` so they
    /// sit below the default recall floor.
    fn post_read_fallback_capture(&self, file_path: &str, offset: i64, limit: i64) -> Result<()> {
        let problems_path = self.sfile("problems");
        if !problems_path.exists() || is_skipped_path(file_path) {
            return Ok(());
        }

        // ISO 8601 strings sort lexically — string compare beats platform
        // date-parsing differences.
        let cutoff = (chrono::Utc::now() - chrono::Duration::minutes(5))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let problems = std::fs::read_to_string(&problems_path).unwrap_or_default();
        let recent_miss = problems
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| {
                v.get("kind").and_then(Value::as_str) == Some("empty_result")
                    && v.get("at")
                        .and_then(Value::as_str)
                        .map(|at| at >= cutoff.as_str())
                        .unwrap_or(false)
            })
            .last();
        let Some(miss) = recent_miss else {
            return Ok(());
        };
        let Some(missed_query) = miss
            .get("query")
            .and_then(Value::as_str)
            .filter(|q| !q.is_empty())
        else {
            return Ok(());
        };

        // A malformed limit (<= 0) would invert the range; clamp so
        // line_end is never below line_start.
        let line_start = offset;
        let line_end = offset.max(offset.saturating_add(limit).saturating_sub(1));
        let rel = self.rel_path(file_path);

        // Dedup: one capture per (query, path, range) per session.
        let key = fnv1a(&format!("{missed_query}:{rel}:{line_start}:{line_end}"));
        let sentinel = self.sfile(&format!("fallback-{key}"));
        if sentinel.exists() {
            return Ok(());
        }

        let payload = json!({
            "type": "fallback_capture",
            "summary": format!("Fallback capture for query: {missed_query}"),
            "query": missed_query,
            "code_refs": [{"path": rel, "line_start": line_start, "line_end": line_end}],
            "_origin": "fallback_capture",
            "_importance": 0.2,
        });
        if self.enqueue(&Job::axil(
            &["store", "context", &payload.to_string()],
            None,
        )) {
            let _ = std::fs::write(&sentinel, "");
            eprintln!(
                "🧠 Axil queued fallback capture: '{missed_query}' → {rel}:{line_start}-{line_end}"
            );
        }
        Ok(())
    }

    /// Track the edit manifest and accumulate content snippets for the
    /// end-of-session entity extraction.
    fn post_edit_log(&self, file_path: &str, snippet: Option<&str>) -> Result<()> {
        // An edit that is not this session's own work (a subagent's, in its
        // worktree or a scratch dir) would block the Stop and land in the
        // session's files_changed.
        let Some(rel) = self.manifest_path(file_path) else {
            return Ok(());
        };
        // An edited manifest or lockfile can change dependency versions:
        // re-ingest the docs of whatever changed (a no-op when nothing did).
        // Checked before the skip below, which drops lockfiles.
        if is_dependency_manifest(file_path) {
            // The project named, not the drainer's working directory, which
            // is the daemon's when the daemon runs the job.
            let mut args = vec!["deps", "refresh", "--if-stale", "--quiet"];
            let dir = Some(&self.project_dir).filter(|dir| dir.is_absolute());
            if let Some(dir) = dir.and_then(|dir| dir.to_str()) {
                args.extend(["--path", dir]);
            }
            self.enqueue(&Job::axil(&args, None).in_deps_env());
        }
        if is_skipped_path(file_path) {
            return Ok(());
        }
        append_line(&self.sfile("manifest"), &rel);
        if let Some(text) = snippet {
            if !text.is_empty() {
                append_line(&self.sfile("content"), truncate_utf8(text, 500));
            }
        }
        Ok(())
    }

    fn post_shell(&self, cmd: &str, exit_code: i64, stdout: &str, stderr: &str) -> Result<()> {
        let subcommands = axil_subcommands(cmd);
        let runs_any = |set: &[&str]| subcommands.iter().any(|s| set.contains(&s.as_str()));
        if exit_code == 0 && !cmd.is_empty() {
            // Heartbeat: the agent just interacted with its own brain.
            if runs_any(STORE_SUBCOMMANDS) {
                self.bump_count("stores");
                eprintln!("🧠 Axil stored (session: {})", self.counts_compact());
            }
            if runs_any(RECALL_SUBCOMMANDS) {
                self.bump_count("recalls");
            }

            // A commit message IS a decision/summary the agent already wrote —
            // capture it as narrative so the Stop guard doesn't demand a
            // re-statement of what's in the commit.
            if runs_git_commit(cmd) {
                self.capture_git_commit();
            }
        }

        if exit_code != 0 {
            self.bump_count("errors");
            if !stdout.is_empty() {
                // High confidence threshold to avoid noise.
                self.enqueue(&Job::axil(
                    &["auto-capture", "-", "--min-confidence", "0.8", "--source", "bash"],
                    Some(truncate_utf8(stdout, 2000)),
                ));
            }
            // Generic build/test failures already flow through auto-capture;
            // only axil-specific failures feed session-heal.
            if !subcommands.is_empty() {
                let event = json!({
                    "kind": "command_failure",
                    "subcommand": extract_axil_subcmd(cmd),
                    "query": cmd,
                    "exit_code": exit_code,
                    "stderr": truncate_utf8(stderr, 500),
                    "at": now_iso(),
                });
                self.log_problem(&event.to_string());
            }
        } else if runs_any(&[
            "recall",
            "code-search",
            "fts",
            "recall-for-file",
            "recall-for-entity",
        ]) {
            // axil read commands return 0 with empty output when nothing
            // matched; a session full of these tells session-heal the index
            // is stale or memory is sparse for the topics being asked.
            if is_empty_axil_output(stdout) {
                let event = json!({
                    "kind": "empty_result",
                    "subcommand": extract_axil_subcmd(cmd),
                    "query": first_quoted_arg(cmd).unwrap_or_default(),
                    "at": now_iso(),
                });
                self.log_problem(&event.to_string());
            }
        }
        Ok(())
    }

    fn capture_git_commit(&self) {
        if self.db.is_none() {
            return;
        }
        // %x1f (unit separator) splits headers in one git call; the body is
        // fetched separately because it can contain newlines.
        let Some(headers) = run_capture(
            Command::new("git")
                .arg("-C")
                .arg(&self.project_dir)
                .args(["log", "-1", "--pretty=%H%x1f%s%x1f%an%x1f%cI"])
                .stdin(Stdio::null()),
        ) else {
            return;
        };
        let parts: Vec<&str> = headers.trim_end().split('\u{1f}').collect();
        let (Some(sha), subject, author, committed_at) = (
            parts.first().filter(|s| !s.is_empty()),
            parts.get(1).copied().unwrap_or(""),
            parts.get(2).copied().unwrap_or(""),
            parts.get(3).copied().unwrap_or(""),
        ) else {
            return;
        };
        // Once per commit: a failed or no-op commit leaves HEAD where it
        // was, and storing it again only adds duplicate recall hits.
        if !self.claim(&format!("commit-{sha}")) {
            return;
        }
        let body = run_capture(
            Command::new("git")
                .arg("-C")
                .arg(&self.project_dir)
                .args(["log", "-1", "--pretty=%b"])
                .stdin(Stdio::null()),
        )
        .unwrap_or_default();
        let files: Vec<String> = run_capture(
            Command::new("git")
                .arg("-C")
                .arg(&self.project_dir)
                .args(["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"])
                .stdin(Stdio::null()),
        )
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();

        // `summary` is what recall shows; `content` (subject and body) is
        // what gets embedded and searched, so the reasoning in the body is
        // findable instead of the sha and author.
        let body = body.trim_end();
        let content = if body.is_empty() {
            subject.to_string()
        } else {
            format!("{subject}\n\n{body}")
        };
        let payload = json!({
            "sha": sha,
            "summary": subject,
            "content": content,
            "subject": subject,
            "body": body,
            "author": author,
            "committed_at": committed_at,
            "files": files,
        });
        if self.enqueue(&Job::axil(
            &["store", "commits", &payload.to_string()],
            None,
        )) {
            self.bump_count("stores");
            let sha7: String = sha.chars().take(7).collect();
            eprintln!("🧠 Axil queued commit {sha7}: {subject}");
        }
    }

    /// The store reminder for a whole-list todo tool (`TodoWrite` and kin),
    /// which reports how many todos are completed: due when that count grew
    /// and nothing narrative was stored (see [`Self::unstored_reminder`]).
    /// Claude Code's task tools report one `TaskUpdate` per task instead
    /// (see [`Self::task_store_reminder`]).
    fn todo_store_reminder(&self, completed: i64) -> Option<&'static str> {
        let sentinel = self.sfile("todos");
        let last: i64 = std::fs::read_to_string(&sentinel)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        // Record the count whether or not the reminder fires, so a later
        // update never re-announces a completion already seen.
        let _ = std::fs::write(&sentinel, completed.to_string());
        if completed <= last {
            return None;
        }
        self.unstored_reminder()
    }

    /// The store reminder for one task marked completed, at most once per
    /// task id. The id is claimed even when the reminder stays silent, so a
    /// later update of the same task can't fire it.
    fn task_store_reminder(&self, task_id: &str) -> Option<&'static str> {
        if !self.claim(&format!("task-{}", fnv1a(task_id))) {
            return None;
        }
        self.unstored_reminder()
    }

    /// [`STORE_REMINDER`] when no narrative row was stored in the last hour.
    /// Fails closed like the 5-edit nudge: a lookup that failed (say, a busy
    /// database) is not "nothing stored", so it stays silent. Callers ask
    /// only once a new completion is seen, because the lookup is a child
    /// process on a synchronous hook.
    fn unstored_reminder(&self) -> Option<&'static str> {
        (self.count_recent_narrative() == Some(0)).then_some(STORE_REMINDER)
    }

    // ── Stop and session end ──────────────────────────────────────────

    /// Stop fires at the end of every turn, so it only guards: when this
    /// turn edited several files and nothing narrative was stored, block
    /// the stop and ask for a store. Session state carries over to the next
    /// turn. Without a session-end event, the session is flushed here too.
    fn on_stop(&self) -> Result<()> {
        let manifest = self.files.manifest_lines();
        let turn: BTreeSet<&str> = manifest
            .iter()
            .skip(self.files.mark("turn"))
            .map(String::as_str)
            .collect();
        let file_count = turn.len();

        // The JSON {"decision":"block"} on stdout is the only channel the
        // harness re-injects into the model — stderr is invisible to it.
        if !self.event.stop_hook_active
            && file_count > 2
            && self.db.is_some()
            && self.count_recent_narrative() == Some(0)
            && !self.has_recent_git_commit()
        {
            let files_json = serde_json::to_string(&turn).unwrap_or_else(|_| "[]".into());
            let reason = format!(
                "Axil brain: {file_count} files were edited this turn but no {NARRATIVE_TABLES_TEXT} row was stored in the last hour (and no git commit). Before stopping, either: (a) commit the work — the commit message is captured as narrative — or (b) run: axil checkpoint '{{\"state\":\"<where things stand>\",\"next_steps\":[\"<remaining work>\"],\"references\":[{{\"kind\":\"file\",\"ref\":\"<path>\"}}]}}' (files touched this turn: {files_json}). After storing, you may stop."
            );
            self.emit_stop_block(&reason);
            // Keep the turn mark: the retried stop must see the same files.
            return Ok(());
        }
        self.files.set_mark("turn", manifest.len());

        if !self.has_session_end_event() {
            self.flush_session(&self.files);
        }
        Ok(())
    }

    /// The session is over: queue its close and remove its temp files. The
    /// harness gives this event very little time, so it only writes a job.
    fn on_session_end(&self) -> Result<()> {
        self.flush_session(&self.files);
        let (stores, recalls) = (self.read_count("stores"), self.read_count("recalls"));
        if stores != 0 || recalls != 0 {
            eprintln!(
                "🧠 Axil session: {stores} stored ∙ {recalls} recalled ∙ {} tools ∙ {} errors",
                self.read_count("tools"),
                self.read_count("errors")
            );
        }
        self.files.cleanup();
        Ok(())
    }
}

/// Shown only when a task completes with nothing narrative stored in the
/// last hour, so it asks for the store that is missing rather than one per
/// task.
const STORE_REMINDER: &str = "A task was marked completed and nothing was stored in Axil in the last hour. If it settled a decision, hit a gotcha or fixed an error, store that now (axil store decisions|errors|context '{...}'), or write an axil checkpoint if the work is wrapping up.";

/// True when this project's Claude Code settings route SessionEnd to the
/// brain, which `axil install` does from this version on.
fn claude_registers_session_end(project_dir: &Path) -> bool {
    ["settings.json", "settings.local.json"].iter().any(|name| {
        std::fs::read_to_string(project_dir.join(".claude").join(name))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.pointer("/hooks/SessionEnd").map(Value::to_string))
            .is_some_and(|hooks| hooks.contains(" hook run"))
    })
}

// ── Write queue and drainer ──────────────────────────────────────────

/// How long the drainer waits, in total, for another process to release the
/// writer lock before giving a job's step up.
const BUSY_WAIT_MAX: Duration = Duration::from_secs(120);

/// How many times drainers give a job up, the database busy past
/// [`BUSY_WAIT_MAX`] each time, before the job is set aside instead of
/// queued again. One give-up is expected: a hook run with `AXIL_DAEMON=off`
/// leaves its write to its own drainer, which can't open the database the
/// daemon holds, and the daemon then runs the job. Three mean the database
/// stayed held, at least 6 minutes in all, through drainers that each found
/// it busy: whatever holds it is not letting go, and the jobs behind this
/// one wait for it, so a person should look.
const BUSY_GIVE_UPS_MAX: u32 = 3;

/// [`BUSY_WAIT_MAX`]; in a debug build, `AXIL_DEBUG_BUSY_WAIT_MS` when set,
/// so a test can watch a drainer give a step up without waiting minutes.
fn busy_wait_max() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("AXIL_DEBUG_BUSY_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    BUSY_WAIT_MAX
}

/// A drain lock held without an OS lock (an older axil's, or any drainer's
/// on a filesystem that refuses OS locks) and untouched this long belonged
/// to a drainer that died.
const DRAIN_LOCK_STALE_SECS: u64 = 30 * 60;

/// Bound on `drain.log`; past it the log starts over.
const DRAIN_LOG_MAX_BYTES: u64 = 1_048_576;

/// A database write a hook asked for, run later by the database's daemon or
/// by `axil hook drain`. Its file says more beside it (see [`JobMeta`]).
#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Job {
    /// One axil command, such as `store commits '{…}'`.
    Axil {
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdin: Option<String>,
        /// For a command that reads the [`crate::DEPS_ENV`] variables
        /// (`deps refresh`): the hook's values of those it had set, so the
        /// command reads the dependency sources the hook's own run would
        /// have. `None` (any other job, or one queued before these were
        /// recorded) runs with the drainer's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env: Option<Vec<(String, String)>>,
    },
    /// A session's close: the `_sessions` row and its links, then worker,
    /// beliefs and session-heal.
    CloseSession {
        session: String,
        project_dir: PathBuf,
        files: Vec<String>,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problems: Option<String>,
        ended_at: String,
        /// When the session last edited a file. `None` in a job queued
        /// before this was recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_edit_at: Option<String>,
    },
}

impl Job {
    fn axil(args: &[&str], stdin: Option<&str>) -> Self {
        Self::Axil {
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: stdin.map(str::to_string),
            env: None,
        }
    }

    /// The same job, with this process's [`crate::DEPS_ENV`] values
    /// recorded for its command. A value that is not text records none, and
    /// the job runs with the drainer's.
    fn in_deps_env(mut self) -> Self {
        if let Self::Axil { env, .. } = &mut self {
            *env = crate::DEPS_ENV
                .iter()
                .filter_map(|name| Some((name, std::env::var_os(name)?)))
                .map(|(name, value)| Some((name.to_string(), value.into_string().ok()?)))
                .collect();
        }
        self
    }
}

/// What a job file says beside its [`Job`], in fields of its own. A drainer
/// that doesn't know a field ignores it.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
struct JobMeta {
    /// The file name of the database the job was queued for, such as
    /// `memory.axil`: a drainer of another database's never runs it. A job
    /// an older build queued names none (see [`not_this_databases`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    db_file: Option<String>,
    /// The hook that queued the job was not told the database's daemon
    /// serves it (the daemon is another build or environment's, was not
    /// asked with `AXIL_DAEMON=off`, did not answer in time, or there is
    /// none), so a daemon leaves the job to a drainer of the hook's own.
    /// Cleared when the job is queued again (see [`requeue_busy`]).
    /// Drainers from before the daemon ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    own_drainer: bool,
    /// The job's write steps that ran, each named by its command, whether
    /// or not it succeeded, before a later step gave up waiting for the
    /// database: the next drainer starts at the first step not among them,
    /// and never runs one of them again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    done: Vec<String>,
    /// A session close's `_sessions` row, once its store ran: the id the
    /// steps after it link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_row: Option<String>,
    /// How many times a drainer gave the job up, the database busy.
    #[serde(default, skip_serializing_if = "is_zero")]
    busy_give_ups: u32,
    /// The step that gave up waiting for the database in this run, if one
    /// did. Not saved.
    #[serde(skip)]
    busy_at: Option<String>,
}

impl JobMeta {
    /// Whether the job's step `command` ran in an earlier run of the job.
    fn did(&self, command: &str) -> bool {
        self.done.iter().any(|d| d == command)
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A job file's content: `job`, with `meta`'s fields beside its own.
fn job_body(job: &Job, meta: &JobMeta) -> serde_json::Result<Vec<u8>> {
    let mut body = serde_json::to_value(job)?;
    if let (Some(fields), Value::Object(meta)) = (body.as_object_mut(), serde_json::to_value(meta)?)
    {
        fields.extend(meta);
    }
    serde_json::to_vec(&body)
}

/// Give `cmd` the [`crate::DEPS_ENV`] values a job recorded (see
/// [`Job::Axil`]), unsetting those it had unset; `None` leaves `cmd`'s.
pub(crate) fn set_deps_env(cmd: &mut Command, env: Option<&[(String, String)]>) {
    let Some(env) = env else { return };
    for name in crate::DEPS_ENV {
        match env.iter().find(|(n, _)| n == name) {
            Some((_, value)) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
}

/// Hook jobs wait next to the database they change, in a queue of its own:
/// `<db dir>/hook-queue/` for `memory.axil`, `<db dir>/hook-queue.<file>/`
/// for any other database file, so databases sharing a directory (a
/// branch, an `AXIL_DB` sibling) never wait behind each other's jobs. Each
/// job also names its database file, and runs on no other (see
/// [`not_this_databases`]). `memory.axil` keeps the queue's old name, which
/// every database in the directory used before: the jobs an earlier build
/// left there name no database.
pub(crate) fn queue_dir(db: &Path) -> PathBuf {
    let dir = db.parent().unwrap_or_else(|| Path::new("."));
    match db.file_name() {
        None => dir.join("hook-queue"),
        Some(name) if name == "memory.axil" => dir.join("hook-queue"),
        Some(name) => dir.join(format!("hook-queue.{}", name.to_string_lossy())),
    }
}

/// The name a job gives the database at `db` (see [`JobMeta::db_file`]).
fn db_file_name(db: &Path) -> Option<String> {
    db.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Why the job `meta` describes, in `dir`, the queue of the database `db`,
/// must not run on that database: `None` when it may.
///
/// A job runs only on the database file it names. One an older build
/// queued names none. In `hook-queue/` it may be any database's in the
/// directory, since before each database file had a queue of its own they
/// all queued there: it runs on `memory.axil` only while no other database
/// sits beside it ([`other_databases`]). In any other queue it was queued by
/// a build that gave each database its own, so it is that database's.
fn not_this_databases(db: &Path, dir: &Path, meta: &JobMeta) -> Option<String> {
    let own = db_file_name(db).unwrap_or_default();
    match &meta.db_file {
        Some(file) if *file == own => None,
        Some(file) => Some(format!("it was queued for {file}, not {own}")),
        None if dir.file_name().is_some_and(|name| name == "hook-queue") => {
            let others = other_databases(db);
            (!others.is_empty()).then(|| {
                format!(
                    "an older axil queued it without naming its database, which may be any of {own}, {}",
                    others.join(", ")
                )
            })
        }
        None => None,
    }
}

/// The first bytes of every file redb writes.
const REDB_MAGIC: [u8; 9] = [b'r', b'e', b'd', b'b', 0x1A, 0x0A, 0xA9, 0x0D, 0x0A];

/// The databases beside the one at `db` in its directory, by file name: a
/// branch of it (`<db>.branch.<name>`), and any other database, named
/// `*.axil` or, since `AXIL_DB` may name any file, written by redb. The
/// files Axil derives from a database's path (its engine companions
/// `.vec`, `.graph`, `.fts` and `.ts`, a branch's, a branch being made) are
/// not databases of their own; another database's companions only ever
/// sit beside that database.
fn other_databases(db: &Path) -> Vec<String> {
    let Some(own) = db_file_name(db) else {
        return Vec::new();
    };
    let dir = match db.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let branch = format!("{own}.branch.");
    let is_redb = |path: &Path| {
        let mut head = [0u8; REDB_MAGIC.len()];
        std::fs::File::open(path)
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head))
            .is_ok_and(|()| head == REDB_MAGIC)
    };
    let mut others: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_file())
                .map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                    )
                })
                .filter(|(name, path)| {
                    if *name == own {
                        false
                    } else if axil_core::is_database_file_name(&own, name) {
                        name.strip_prefix(&branch)
                            .is_some_and(|rest| !rest.is_empty() && !rest.contains('.'))
                    } else {
                        name.ends_with(".axil") || is_redb(path)
                    }
                })
                .map(|(name, _)| name)
                .collect()
        })
        .unwrap_or_default();
    others.sort();
    others
}

/// The project the database at `db` belongs to: the directory holding its
/// `.axil/`, else the database's own directory. A drainer the daemon starts
/// runs there, as one a hook in the project starts does.
#[cfg_attr(not(unix), allow(dead_code))] // the daemon's
pub(crate) fn project_dir_of(db: &Path) -> PathBuf {
    let dir = db.parent().unwrap_or_else(|| Path::new("."));
    match (dir.file_name(), dir.parent()) {
        (Some(name), Some(parent)) if name == ".axil" => parent.to_path_buf(),
        _ => dir.to_path_buf(),
    }
}

/// Write `job` to the queue atomically (temp file, then rename), so the
/// drainer never reads half a job. Names sort by creation time, which is the
/// order jobs run in. `own_drainer` marks it for a drainer of this
/// process's own (see [`JobMeta::own_drainer`]).
fn write_job(db: &Path, job: &Job, own_drainer: bool) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let dir = queue_dir(db);
    let meta = JobMeta {
        db_file: db_file_name(db),
        own_drainer,
        ..JobMeta::default()
    };
    let Ok(body) = job_body(job, &meta) else {
        return false;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let name = format!(
        "{}-{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, body).is_ok()
        && std::fs::rename(&tmp, dir.join(format!("{name}.job"))).is_ok()
}

pub(crate) fn spawn_drainer(exe: &Path, db: &Path, cwd: &Path) {
    let args = [
        "--db".to_string(),
        db.to_string_lossy().into_owned(),
        "hook".into(),
        "drain".into(),
    ];
    // A drainer started with no job queued (to convert a table index) may
    // find no queue yet, and the shell can not append its log to a file in a
    // directory that does not exist.
    let dir = queue_dir(db);
    let _ = std::fs::create_dir_all(&dir);
    let _ = spawn_detached(exe, &args, cwd, Log::Append(&dir.join("drain.log")));
}

/// How long a drainer waits for a daemon that does not serve its process
/// to hand it the queue.
const HANDOVER_WAIT: Duration = Duration::from_secs(60);

/// `axil hook drain`: run the queued hook writes in order, one drainer at a
/// time. A hook starts one detached when the database's daemon does not
/// drain the queue for it. One that finds the lock held exits at once,
/// since the running one will reach the new job; except that a daemon that
/// does not serve this process leaves this process's jobs to it, so it
/// waits for the daemon to let go of the queue.
pub(crate) fn drain(db: &Path) -> Result<i32> {
    let exe = std::env::current_exe()?;
    let dir = queue_dir(db);
    #[cfg(unix)]
    let handed_over = match crate::daemon::client::queue_served(db) {
        Some(true) if crate::daemon::client::poke(db) => return Ok(0),
        Some(true) => None,
        // A daemon that does not serve this process, or was not asked (or
        // did not answer), and may be draining: it lets go of the queue at
        // this process's jobs.
        Some(false) => Some(Instant::now() + HANDOVER_WAIT),
        None if crate::daemon::client::may_have_daemon(db) => Some(Instant::now() + HANDOVER_WAIT),
        None => None,
    };
    #[cfg(not(unix))]
    let handed_over: Option<Instant> = None;
    convert_table_index(db, &dir);
    let mut runner = SubprocessRunner::new(&exe, db);
    loop {
        let lock = DrainLock::acquire(&dir).or_else(|| {
            let until = handed_over?;
            wait_for_handover(&dir, until)
        });
        let Some(lock) = lock else {
            return Ok(0);
        };
        set_aside_interrupted(&dir);
        while let Some(job) = next_job(&dir) {
            lock.touch();
            let claim = JobClaim::new(&job);
            let _ = run_job_file(&mut runner, &exe, db, &dir, &claim);
            // The database stayed busy: the job is queued again, and every
            // job after it would find the database as busy. Whichever
            // drainer next finds it free runs them: the daemon, once this
            // one lets go of the queue, or a later hook's.
            if claim.state() == Claim::Busy {
                return Ok(0);
            }
        }
        drop(lock);
        // A job queued after the last scan but before the lock dropped saw a
        // live drainer and left it to us: look once more.
        if next_job(&dir).is_none() {
            return Ok(0);
        }
    }
}

/// Open the database once before the queue, when its table index is in the
/// legacy layout or the file was not closed cleanly: the writable open
/// converts a legacy table index, and repairs such a file first. A hook
/// leaves both to its drainer rather than run a lookup that would do them
/// under its time limit ([`HookCtx::table_index_left_to_drainer`]). A file
/// another process holds is asked again until it lets go, for a moment: a
/// hook waiting for the conversion reads it meanwhile. One held longer is
/// left to its holder, and not taken from a daemon: one of this build
/// converted it on its own open.
fn convert_table_index(db: &Path, dir: &Path) {
    convert_table_index_waiting(db, dir, CONVERT_BUSY_WAIT);
}

/// How long a drainer's conversion waits out the database held by another
/// process: a hook waiting for the conversion reads the file every 50 ms,
/// and each read holds it for a moment.
const CONVERT_BUSY_WAIT: Duration = Duration::from_secs(2);

/// [`convert_table_index`], waiting up to `busy_wait` for a database
/// another process holds. What the log says comes from the open itself:
/// drainers started at once each find the file legacy, and only the first
/// open converts it.
fn convert_table_index_waiting(db: &Path, dir: &Path, busy_wait: Duration) {
    let started = Instant::now();
    let opened = loop {
        match axil_core::Storage::table_index_state(db) {
            Ok(TableIndexState::Legacy | TableIndexState::Unclean) => {}
            Err(e) if e.is_busy() && started.elapsed() < busy_wait => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            // Keyed, missing, or held all this time.
            _ => return,
        }
        match axil_core::Storage::open(db) {
            Err(e) if e.is_busy() && started.elapsed() < busy_wait => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other,
        }
    };
    let line = match opened {
        Ok(storage) => {
            let done = match (
                storage.repaired_on_open(),
                storage.converted_table_index_on_open(),
            ) {
                (true, true) => {
                    "repaired the database, not closed cleanly, and converted its table index \
                     to the keyed layout"
                }
                (true, false) => {
                    "repaired the database, not closed cleanly, and left its table index keyed"
                }
                (false, true) => "converted the table index to the keyed layout",
                // Another process did it after this one asked.
                (false, false) => return,
            };
            drop(storage);
            format!("{done} in {} ms", started.elapsed().as_millis())
        }
        // Another process has it, and converts it if it needs it.
        Err(e) if e.is_busy() => return,
        Err(e) => format!("could not open the database to convert its table index: {e}"),
    };
    let _ = std::fs::create_dir_all(dir);
    drain_log(dir, &line);
}

/// The queue, once a daemon that does not serve this process lets go of it
/// to run the jobs left for this process's drainer: `None` once none is
/// left, or at `until`.
fn wait_for_handover(dir: &Path, until: Instant) -> Option<DrainLock> {
    loop {
        if !queue_files(dir, "job").iter().any(|j| for_own_drainer(j)) {
            return None;
        }
        if Instant::now() >= until {
            drain_log(
                dir,
                "the daemon did not hand over the queue; leaving the jobs to it",
            );
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
        if let Some(lock) = DrainLock::acquire(dir) {
            return Some(lock);
        }
    }
}

/// Whether the queued job at `path` is for a drainer of its hook's own
/// (see [`JobMeta::own_drainer`]).
pub(crate) fn for_own_drainer(path: &Path) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|body| serde_json::from_slice::<JobMeta>(&body).ok())
        .is_some_and(|meta| meta.own_drainer)
}

/// The queue's `drain.lock`, held by an OS file lock on the open handle.
///
/// The OS drops that lock when the holder exits by any means, SIGKILL
/// included, so a dead drainer's lock is free at once, and a live one is
/// never judged stale however long a job runs or the laptop sleeps. The file
/// itself is still touched per job and removed on drop: an older axil only
/// checks that the file exists and how old it is, and that keeps it backing
/// off while this one drains.
///
/// This lock is the one thing that makes a drainer the only one: anything
/// else that runs this queue, a long-lived process included, has to hold it
/// too, on this same file. A lock on any other file would not exclude a
/// one-shot drainer, whose first act (setting aside `.running` jobs) would
/// then take the other's in-flight job.
///
/// On a filesystem that refuses OS locks (some network, FUSE or container
/// mounts) it falls back to the protocol older axils use: the file is
/// created exclusively, carries a bare pid, and is judged stale by its age.
/// A file tagged by an OS-lock holder is never judged by age, since a failed
/// lock call cannot tell whether that holder still runs: if OS locks stop
/// working after such a holder was killed, the file stays until removed by
/// hand, and `drain.log` says why each drainer left it.
///
/// On Unix a spawned child gets a copy of every open handle until it execs,
/// and the OS lock goes only with the last copy. In a process that spawns
/// from one thread while another takes or drops this lock, the lock can
/// outlive the drop by that moment, and a drainer that checks then sees it
/// held.
pub(crate) struct DrainLock {
    path: PathBuf,
    /// The OS-locked handle, or `None` when the lock is held by the file's
    /// existence alone. On Windows it is closed before the file is removed.
    file: Option<std::fs::File>,
}

/// Content prefix that marks `drain.lock` as written by a drainer that holds
/// the OS lock. A bare pid means an older axil wrote it, or a drainer that
/// could not take an OS lock.
const DRAIN_LOCK_TAG: &str = "flock";

impl DrainLock {
    pub(crate) fn acquire(dir: &Path) -> Option<Self> {
        Self::acquire_with(dir, std::fs::File::try_lock)
    }

    /// `acquire`, with the OS lock call passed in so tests can stand in for a
    /// filesystem that refuses it.
    fn acquire_with(
        dir: &Path,
        try_lock: impl Fn(&std::fs::File) -> Result<(), std::fs::TryLockError>,
    ) -> Option<Self> {
        let path = dir.join("drain.lock");
        // The holder unlinks the path before its lock goes, so a process that
        // locked the old inode in that gap finds the path moved on and retries
        // against the new file. A stale lock without an OS lock is removed
        // and the next pass creates it anew.
        for _ in 0..4 {
            // Create exclusively when the path is free, so that when OS locks
            // are refused the creator alone holds the lock, as it did before.
            let (file, created) = match open_lock_file(&path, true) {
                Ok(file) => (file, true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    match open_lock_file(&path, false) {
                        Ok(file) => (file, false),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(_) => return None,
                    }
                }
                Err(_) => return None,
            };
            match try_lock(&file) {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return None,
                Err(std::fs::TryLockError::Error(e)) => {
                    // Only a drainer that held the OS lock writes the tag, and
                    // it refreshes the file only between jobs. This call's lock
                    // attempt failing says nothing about that holder, so the
                    // age rule could take the queue from it mid-job.
                    if !created && read_lock_body(&file).starts_with(DRAIN_LOCK_TAG) {
                        drain_log(
                            dir,
                            &format!(
                                "OS file lock on drain.lock failed ({e}) and the file \
                                 names an OS-lock holder; leaving the queue to it"
                            ),
                        );
                        return None;
                    }
                    drop(file);
                    if created {
                        let lock = Self { path, file: None };
                        lock.touch();
                        drain_log(
                            dir,
                            &format!(
                                "OS file locks unavailable on drain.lock ({e}); \
                                 holding it by existence and age instead"
                            ),
                        );
                        return Some(lock);
                    }
                    if legacy_lock_live(&path) {
                        return None;
                    }
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
            }
            if !same_file(&file, &path) {
                continue;
            }
            if legacy_holder_live(&file) {
                return None;
            }
            let lock = Self {
                path,
                file: Some(file),
            };
            lock.touch();
            return Some(lock);
        }
        None
    }

    /// Rewrite the tag and pid, which also refreshes the mtime an older axil
    /// reads as liveness. Without an OS lock it writes the bare pid, the
    /// form every drainer reads as a lock judged by age.
    pub(crate) fn touch(&self) {
        use std::io::{Seek as _, Write as _};
        let Some(mut file) = self.file.as_ref() else {
            let _ = std::fs::write(&self.path, std::process::id().to_string());
            return;
        };
        let _ = file.set_len(0);
        let _ = file.seek(std::io::SeekFrom::Start(0));
        let _ = write!(file, "{DRAIN_LOCK_TAG} {}", std::process::id());
    }
}

impl Drop for DrainLock {
    #[cfg(unix)]
    fn drop(&mut self) {
        // Unlink first, then let the handle close and release the lock, so
        // nobody can lock this inode after the path stops naming it and
        // believe they own the queue. Skip it if the path already names
        // another file (an older axil judged this one stale and replaced it).
        match &self.file {
            Some(file) if same_file(file, &self.path) => {
                let _ = std::fs::remove_file(&self.path);
            }
            Some(_) => {}
            None => remove_if_own_pid(&self.path),
        }
    }

    #[cfg(not(unix))]
    fn drop(&mut self) {
        // No handle to this file shares delete access, so the path cannot be
        // removed while any is open. Close ours (releasing the lock), then
        // remove it: that fails harmlessly if another drainer opened it in
        // between, and that drainer removes it when done.
        match self.file.take() {
            Some(file) => {
                drop(file);
                let _ = std::fs::remove_file(&self.path);
            }
            None => remove_if_own_pid(&self.path),
        }
    }
}

/// Open a lock file (`drain.lock`, a reembed's lock) for reading and
/// writing, creating it exclusively when `create_new` is set.
pub(crate) fn open_lock_file(path: &Path, create_new: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(create_new);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_SHARE_READ | FILE_SHARE_WRITE without FILE_SHARE_DELETE. The
        // std default shares delete, and Windows 10+ then unlinks the name at
        // once while handles stay open, which would let a second holder lock
        // an orphaned file. Without it the path cannot move under a holder.
        options.share_mode(0x1 | 0x2);
    }
    options.open(path)
}

/// Whether `path` still names the file open as `file`.
#[cfg(unix)]
pub(crate) fn same_file(file: &std::fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Whether `path` still names the file open as `file`. `open_lock_file`
/// withholds delete sharing, so neither this axil nor an older one can
/// remove or rename the path while `file` is open.
#[cfg(not(unix))]
pub(crate) fn same_file(_file: &std::fs::File, _path: &Path) -> bool {
    true
}

/// Remove a lock held without an OS lock, unless another drainer has since
/// judged it stale and written its own pid.
fn remove_if_own_pid(path: &Path) {
    if std::fs::read_to_string(path).is_ok_and(|body| body.trim() == std::process::id().to_string())
    {
        let _ = std::fs::remove_file(path);
    }
}

/// With the OS lock in hand, a drainer from an older axil may still be live:
/// it never takes the OS lock and only writes its bare pid. Honor its lock
/// until the mtime rule it used goes stale. An empty file is one this call
/// just created, or a new drainer's that died before its first touch, and is
/// free. (For an instant it can also be an older axil's before its first
/// write; both drainers then run, which the per-job rename claim tolerates.)
fn legacy_holder_live(file: &std::fs::File) -> bool {
    let body = read_lock_body(file);
    if body.is_empty() || body.starts_with(DRAIN_LOCK_TAG) {
        return false;
    }
    lock_age_fresh(file.metadata())
}

/// The trimmed content of a freshly opened `drain.lock`, or "" when it
/// cannot be read (on Windows, while another handle holds the OS lock).
fn read_lock_body(file: &std::fs::File) -> String {
    use std::io::Read as _;
    let mut body = String::new();
    if (&*file).read_to_string(&mut body).is_err() {
        return String::new();
    }
    body.trim().to_string()
}

/// Without OS locks, the lock is live while the file is fresh by the mtime
/// rule, whatever it holds: an empty file is a creator that has not written
/// its pid yet.
fn legacy_lock_live(path: &Path) -> bool {
    lock_age_fresh(std::fs::metadata(path))
}

fn lock_age_fresh(meta: std::io::Result<std::fs::Metadata>) -> bool {
    meta.and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age.as_secs() <= DRAIN_LOCK_STALE_SECS)
}

fn queue_files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == ext))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

pub(crate) fn next_job(dir: &Path) -> Option<PathBuf> {
    queue_files(dir, "job").into_iter().next()
}

/// With the lock held, a `.running` job belonged to a drainer that died
/// mid-job, so some of its writes may have landed. It is never retried
/// (that could write twice): it moves to `interrupted/` for a person to
/// look at.
pub(crate) fn set_aside_interrupted(dir: &Path) {
    for path in queue_files(dir, "running") {
        if let Some(name) = set_aside(dir, &path) {
            drain_log(
                dir,
                &format!("set aside interrupted job {name}, not retried"),
            );
        }
    }
}

/// Move the queued file at `path` into the queue's `interrupted/`, where no
/// drainer runs it; its name, when it went.
fn set_aside(dir: &Path, path: &Path) -> Option<String> {
    let dest = dir.join("interrupted");
    let _ = std::fs::create_dir_all(&dest);
    let name = path.file_name()?;
    std::fs::rename(path, dest.join(name)).ok()?;
    Some(name.to_string_lossy().into_owned())
}

pub(crate) fn drain_log(dir: &Path, line: &str) {
    let path = dir.join("drain.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > DRAIN_LOG_MAX_BYTES) {
        let _ = std::fs::remove_file(&path);
    }
    append_line(&path, &format!("{} {line}", now_iso()));
}

/// Where a queued job's run stands: whether a write of it has started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Claim {
    /// None has: the file is still `.job`.
    Waiting,
    /// One has: the file is `.running`, the in-flight mark.
    Claimed,
    /// One was kept from starting, its drainer stopping: the job is left
    /// queued, whole, for the next drainer.
    Withheld,
    /// The file was gone when a write was to start: another drainer has
    /// it.
    Lost,
    /// One gave up waiting for the database, which another process held
    /// past [`BUSY_WAIT_MAX`]: none starts after it, and the job goes back
    /// to the queue at that step (see [`requeue_busy`]).
    Busy,
}

/// A queued job, claimed lazily: renamed from `.job` to `.running` only as
/// its first write starts. A drainer stopping (a daemon shutting down)
/// while the job still waits, for the writer lock or for the database,
/// leaves it queued whole, rather than marked in flight and so set aside
/// as interrupted, never run. Once a write has started, the job is in
/// flight: its drainer runs the rest, and one killed then leaves it
/// `.running`, never run again. The one way back to the queue is a write
/// that gives up waiting for the database ([`Claim::Busy`]): its drainer
/// queues the job again, recording the steps that ran.
pub(crate) struct JobClaim {
    job: PathBuf,
    state: std::sync::Mutex<Claim>,
}

impl JobClaim {
    pub(crate) fn new(job: &Path) -> Self {
        Self {
            job: job.to_path_buf(),
            state: std::sync::Mutex::new(Claim::Waiting),
        }
    }

    /// For a write about to start: whether it may, the job claimed if this
    /// is its first. With `may_claim` false (the drainer is stopping), a
    /// job none of whose writes has started is withheld instead, and none
    /// of its writes starts.
    pub(crate) fn start(&self, may_claim: bool) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *state == Claim::Waiting {
            *state = if !may_claim {
                Claim::Withheld
            } else if std::fs::rename(&self.job, self.job.with_extension("running")).is_ok() {
                Claim::Claimed
            } else {
                Claim::Lost
            };
        }
        *state == Claim::Claimed
    }

    /// Keep any write of the job from starting from now on, unless one
    /// has: whether one has.
    #[cfg_attr(not(unix), allow(dead_code))] // the daemon's
    pub(crate) fn withhold(&self) -> bool {
        self.start(false) || self.state() == Claim::Busy
    }

    /// For a write that gave up waiting for the database: no write of the
    /// job starts from now on, and the job goes back to the queue.
    pub(crate) fn give_up_busy(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *state == Claim::Claimed {
            *state = Claim::Busy;
        }
    }

    pub(crate) fn state(&self) -> Claim {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Why a write of a job its drainer withheld did not run.
pub(crate) const WITHHELD: &str = "its drainer stopped before it started";

/// Run the queued job `claim` is for, from the first step an earlier run
/// did not (see [`JobMeta::done`]), claiming it as its first write starts
/// (see [`JobClaim`]), and remove it. A failed job is logged and dropped,
/// not retried. One that is not for `db` (see [`not_this_databases`]) is
/// set aside in `interrupted/`, logged, and not run. One whose step gave
/// up waiting for the database goes back to the queue instead
/// ([`requeue_busy`]). Returns whether it ran and succeeded, or `None` when
/// it did not run, or not in full: withheld, left queued for the next
/// drainer, or taken by another.
pub(crate) fn run_job_file(
    runner: &mut impl JobRunner,
    exe: &Path,
    db: &Path,
    dir: &Path,
    claim: &JobClaim,
) -> Option<bool> {
    let name = claim
        .job
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let body = std::fs::read(&claim.job).ok()?;
    let read = serde_json::from_slice::<Job>(&body)
        .and_then(|job| Ok((job, serde_json::from_slice::<JobMeta>(&body)?)));
    let Ok((job, mut meta)) = read else {
        // Never deleted: one a newer build queued is kept for its owner to
        // see, and the queue goes on past it.
        set_aside(dir, &claim.job);
        drain_log(
            dir,
            &format!("job {name} failed: unreadable job file (set aside, not run)"),
        );
        return Some(false);
    };
    if let Some(why) = not_this_databases(db, dir, &meta) {
        set_aside(dir, &claim.job);
        drain_log(dir, &format!("job {name} set aside, not run: {why}"));
        return Some(false);
    }
    let result = run_job(runner, claim, exe, db, &job, &mut meta);
    match claim.state() {
        Claim::Lost => return None,
        Claim::Withheld => {
            drain_log(dir, &format!("job {name} left queued: {WITHHELD}"));
            return None;
        }
        Claim::Busy => {
            requeue_busy(dir, claim, &name, &job, meta);
            return None;
        }
        // Run (or failed) in full; or none of its writes started, each
        // failing before it could, and it is done all the same.
        Claim::Claimed => {
            let _ = std::fs::remove_file(claim.job.with_extension("running"));
        }
        Claim::Waiting => {
            let _ = std::fs::remove_file(&claim.job);
        }
    }
    if let Err(e) = &result {
        drain_log(dir, &format!("job {name} failed: {e}"));
    }
    Some(result.is_ok())
}

/// Put the job `claim` is for, `.running` with a step that gave up waiting
/// for the database, back in the queue as `.job` under its own name, so it
/// keeps its place. `meta` records the steps that ran and one more give-up,
/// and no longer marks the job for its hook's own drainer: whichever
/// drainer next finds the database free runs the rest, the database's
/// daemon included. At the [`BUSY_GIVE_UPS_MAX`]th give-up the job is set
/// aside in `interrupted/` instead, still `.job`, so moving it back
/// resumes it. It is never deleted: one whose record can't be written stays
/// `.running`, and the next drainer sets it aside.
fn requeue_busy(dir: &Path, claim: &JobClaim, name: &str, job: &Job, mut meta: JobMeta) {
    let running = claim.job.with_extension("running");
    let step = meta.busy_at.take().unwrap_or_default();
    meta.busy_give_ups += 1;
    meta.own_drainer = false;
    let tmp = claim.job.with_extension("tmp");
    let recorded = job_body(job, &meta).is_ok_and(|body| {
        std::fs::write(&tmp, body).is_ok() && std::fs::rename(&tmp, &running).is_ok()
    });
    if !recorded {
        let _ = std::fs::remove_file(&tmp);
        drain_log(
            dir,
            &format!(
                "job {name}: the database was busy at `axil {step}`, and the job's progress could not be recorded (left running, to be set aside)"
            ),
        );
        return;
    }
    let busy = meta.busy_give_ups;
    if busy >= BUSY_GIVE_UPS_MAX {
        let dest = dir.join("interrupted");
        let _ = std::fs::create_dir_all(&dest);
        if std::fs::rename(&running, dest.join(format!("{name}.job"))).is_ok() {
            drain_log(
                dir,
                &format!(
                    "job {name} set aside, not run again: the database was busy at `axil {step}` for {busy} drainers in turn (steps done: {})",
                    if meta.done.is_empty() {
                        "none".to_string()
                    } else {
                        meta.done.join(", ")
                    }
                ),
            );
        }
    } else if std::fs::rename(&running, &claim.job).is_ok() {
        drain_log(
            dir,
            &format!(
                "job {name} queued again: the database was busy at `axil {step}` past {:?} ({busy} of {BUSY_GIVE_UPS_MAX} give-ups); it resumes there once a drainer finds the database free",
                busy_wait_max()
            ),
        );
    }
}

/// What runs the steps of a queued job, each one axil command line: a
/// child process per step for `hook drain`, the open database in the
/// database's daemon.
pub(crate) trait JobRunner {
    /// Run `axil --db <db> <args>` on the queue's database, with `stdin`
    /// piped in (`None`: an empty stdin) and the [`crate::DEPS_ENV`] values
    /// `env` (see [`Job::Axil`]), and return what it printed on stdout when
    /// it exited 0, or why it failed. The step is a write of the job
    /// `claim` is for: it asks [`JobClaim::start`] as it starts, and does
    /// not run when refused. One that gives up waiting for the database,
    /// another process holding it, says so with [`JobClaim::give_up_busy`].
    fn write(
        &mut self,
        args: &[String],
        stdin: Option<&str>,
        env: Option<&[(String, String)]>,
        claim: &JobClaim,
    ) -> std::result::Result<String, String>;

    /// Run `axil <args>`, a command that opens no database, with `stdin`
    /// piped in, and return what it printed on stdout when it exited 0.
    fn read(&mut self, args: &[&str], stdin: &[u8]) -> Option<String>;
}

/// The runner `hook drain` uses: each step a child process of `exe`,
/// waiting while another process holds the writer lock.
pub(crate) struct SubprocessRunner<'a> {
    exe: &'a Path,
    db: &'a Path,
    /// Set on every child.
    env: Vec<(&'static str, &'static str)>,
    /// Where each child runs; this process's working directory when `None`.
    cwd: Option<&'a Path>,
    /// How long a step waits for another process to let go of the
    /// database before it gives up.
    busy_wait: Duration,
}

impl<'a> SubprocessRunner<'a> {
    pub(crate) fn new(exe: &'a Path, db: &'a Path) -> Self {
        Self {
            exe,
            db,
            env: Vec::new(),
            cwd: None,
            busy_wait: busy_wait_max(),
        }
    }

    /// The same, a step giving up after `wait` on a busy database.
    #[cfg(test)]
    fn busy_wait(mut self, wait: Duration) -> Self {
        self.busy_wait = wait;
        self
    }

    /// The same, with `name=value` set on every child.
    #[cfg_attr(not(unix), allow(dead_code))] // the daemon's
    pub(crate) fn with_env(mut self, name: &'static str, value: &'static str) -> Self {
        self.env.push((name, value));
        self
    }

    /// The same, each child run in `cwd`.
    #[cfg_attr(not(unix), allow(dead_code))] // the daemon's
    pub(crate) fn in_dir(mut self, cwd: &'a Path) -> Self {
        self.cwd = Some(cwd);
        self
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(self.exe);
        cmd.envs(self.env.iter().copied());
        if let Some(cwd) = self.cwd {
            cmd.current_dir(cwd);
        }
        cmd
    }
}

impl JobRunner for SubprocessRunner<'_> {
    fn write(
        &mut self,
        args: &[String],
        stdin: Option<&str>,
        env: Option<&[(String, String)]>,
        claim: &JobClaim,
    ) -> std::result::Result<String, String> {
        if !claim.start(true) {
            return Err("another drainer took the job".into());
        }
        let command = || {
            let mut cmd = self.command();
            set_deps_env(&mut cmd, env);
            cmd
        };
        let result = run_write(command, self.db, args, stdin, self.busy_wait);
        result.map_err(|(why, busy)| {
            if busy {
                claim.give_up_busy();
            }
            why
        })
    }

    fn read(&mut self, args: &[&str], stdin: &[u8]) -> Option<String> {
        run_capture_stdin(self.command().args(args), stdin)
    }
}

/// Run `job`'s steps, those an earlier run of it ran left out (see
/// [`JobMeta::done`]), recording in `meta` each that runs. Once a step
/// gives up waiting for the database, none after it runs.
fn run_job(
    runner: &mut impl JobRunner,
    claim: &JobClaim,
    exe: &Path,
    db: &Path,
    job: &Job,
    meta: &mut JobMeta,
) -> std::result::Result<(), String> {
    match job {
        Job::Axil { args, stdin, env } => {
            match run_step(runner, claim, meta, args, stdin.as_deref(), env.as_deref()) {
                Some(result) => result.map(drop),
                None => Ok(()),
            }
        }
        Job::CloseSession {
            session,
            project_dir,
            files,
            content,
            problems,
            ended_at,
            last_edit_at,
        } => {
            if !files.is_empty() {
                let row = if meta.did("store") {
                    meta.session_row.clone()
                } else {
                    let entities: Value = Some(content.as_str())
                        .filter(|c| !c.is_empty())
                        .and_then(|c| runner.read(&["extract-entities", "-"], c.as_bytes()))
                        .and_then(|out| serde_json::from_str(out.trim()).ok())
                        .unwrap_or_else(|| json!([]));
                    let entity_count = entities.as_array().map_or(0, Vec::len);
                    let mut record = json!({
                        "session": session,
                        "files_changed": files,
                        "file_count": files.len(),
                        "entities": entities,
                        "entity_count": entity_count,
                        "ended_at": ended_at,
                    });
                    if let Some(at) = last_edit_at {
                        record["last_edit_at"] = json!(at);
                    }
                    let args = ["store".into(), "_sessions".into(), record.to_string()];
                    let Some(stored) = run_step(runner, claim, meta, &args, None, None) else {
                        return Ok(());
                    };
                    meta.session_row = serde_json::from_str::<Value>(stored?.trim())
                        .ok()
                        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string));
                    meta.session_row.clone()
                };
                // A build without `auto-link` has no step to run: one in a
                // process of its own would only fail to parse.
                #[cfg(all(feature = "embed", feature = "graph"))]
                if let Some(id) = row {
                    let _ = run_step(runner, claim, meta, &["auto-link".into(), id], None, None);
                }
                #[cfg(not(all(feature = "embed", feature = "graph")))]
                let _ = row;
                // Consolidation, connections, inference, decay — then beliefs.
                let worker = ["worker".into(), "run".into()];
                let _ = run_step(runner, claim, meta, &worker, None, None);
                let beliefs = ["beliefs".into(), "--generate".into()];
                let _ = run_step(runner, claim, meta, &beliefs, None, None);
            }
            let problems = problems.as_deref();
            session_heal(runner, claim, meta, exe, db, session, project_dir, problems);
            Ok(())
        }
    }
}

/// Run the job's write step `args`, as [`JobRunner::write`] does, and
/// record in `meta` that it ran. `None`, running nothing, for a step an
/// earlier run of the job ran, and for every step once one gave up waiting
/// for the database; and for that step itself, which is left for the next
/// run of the job.
fn run_step(
    runner: &mut impl JobRunner,
    claim: &JobClaim,
    meta: &mut JobMeta,
    args: &[String],
    stdin: Option<&str>,
    env: Option<&[(String, String)]>,
) -> Option<std::result::Result<String, String>> {
    let command = args.first().map(String::as_str).unwrap_or_default();
    if meta.did(command) || claim.state() == Claim::Busy {
        return None;
    }
    let result = runner.write(args, stdin, env, claim);
    match claim.state() {
        Claim::Busy => {
            meta.busy_at = Some(command.to_string());
            None
        }
        Claim::Claimed => {
            meta.done.push(command.to_string());
            Some(result)
        }
        _ => Some(result),
    }
}

/// Run one axil command against `db`, waiting up to `busy_wait` while
/// another process holds the writer lock. Retrying a busy open is safe: it
/// fails before anything is written. Fails with why, and whether it gave
/// up on the database busy.
fn run_write(
    command: impl Fn() -> Command,
    db: &Path,
    args: &[String],
    stdin: Option<&str>,
    busy_wait: Duration,
) -> std::result::Result<String, (String, bool)> {
    use std::io::Write as _;
    let mut delay = Duration::from_millis(250);
    let mut waited = Duration::ZERO;
    loop {
        let child = command()
            .arg("--db")
            .arg(db)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = child.map_err(|e| (e.to_string(), false))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            let _ = pipe.write_all(text.as_bytes());
        }
        let out = child
            .wait_with_output()
            .map_err(|e| (e.to_string(), false))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let busy = err.contains("database busy");
        if busy && waited < busy_wait {
            let delay_now = delay.min(busy_wait - waited);
            std::thread::sleep(delay_now);
            waited += delay_now;
            delay = (delay * 2).min(Duration::from_secs(8));
            continue;
        }
        return Err((step_failed(args, &err), busy));
    }
}

/// Why a job's step `args` failed, from what it printed on stderr: its last
/// line.
pub(crate) fn step_failed(args: &[String], stderr: &str) -> String {
    let command = args.first().map(String::as_str).unwrap_or("");
    let reason = stderr
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    format!("`axil {command}` failed: {reason}")
}

/// Run session-heal, unless an earlier run of the job did or a step before
/// it gave up waiting for the database (see [`run_step`]), and act on its
/// hints. The one auto-fix today: `stale_structural_index` spawns a
/// detached `axil index` so the next session's queries hit a fresh index.
/// The lock file throttles repeats within the 5-minute stale window.
#[allow(clippy::too_many_arguments)]
fn session_heal(
    runner: &mut impl JobRunner,
    claim: &JobClaim,
    meta: &mut JobMeta,
    exe: &Path,
    db: &Path,
    session: &str,
    project_dir: &Path,
    problems: Option<&str>,
) {
    if meta.did("session-heal") || claim.state() == Claim::Busy {
        return;
    }
    let mut args: Vec<String> = vec!["session-heal".into(), "--session".into(), session.into()];
    let problems_file = problems.map(|text| {
        let path = queue_dir(db).join(format!("{}.problems", sanitize_id(session)));
        let _ = std::fs::write(&path, text);
        path
    });
    if let Some(path) = &problems_file {
        args.push("--problems-file".into());
        args.push(path.to_string_lossy().into_owned());
    }
    let out = run_step(runner, claim, meta, &args, None, None);
    if let Some(path) = &problems_file {
        let _ = std::fs::remove_file(path);
    }
    let Some(Ok(out)) = out else { return };
    let Ok(report) = serde_json::from_str::<Value>(out.trim()) else {
        return;
    };
    let stale = report
        .get("hints")
        .and_then(Value::as_array)
        .is_some_and(|hints| {
            hints
                .iter()
                .any(|h| h.get("kind").and_then(Value::as_str) == Some("stale_structural_index"))
        });
    if !stale {
        return;
    }

    let axil_dir = project_dir.join(".axil");
    let lock = axil_dir.join("index-refresh.lock");
    let log = axil_dir.join("index-refresh.log");
    let recent = std::fs::metadata(&lock)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age.as_secs() < 300);
    if recent {
        return;
    }
    let _ = std::fs::create_dir_all(&axil_dir);
    let _ = std::fs::write(&lock, chrono::Utc::now().timestamp().to_string());
    let args = [
        "--db".to_string(),
        db.to_string_lossy().into_owned(),
        "index".into(),
        project_dir.to_string_lossy().into_owned(),
    ];
    if spawn_detached(exe, &args, project_dir, Log::Append(&log)).is_err() {
        let _ = std::fs::remove_file(&lock);
    }
}

// ── Pure helpers ─────────────────────────────────────────────────────

/// PascalCase event name shared by the Claude/Codex/Droid wire format —
/// required inside hookSpecificOutput (Codex validates it as a const).
fn claude_event_name(kind: EventKind) -> &'static str {
    match kind {
        EventKind::UserPrompt => "UserPromptSubmit",
        EventKind::SessionStart => "SessionStart",
        EventKind::PreTool => "PreToolUse",
        EventKind::PostTool => "PostToolUse",
        EventKind::Stop => "Stop",
        EventKind::SessionEnd => "SessionEnd",
        // Antigravity-only; never appears in a Claude-style response.
        EventKind::PreModel => "PreInvocation",
    }
}

/// The env var each harness sets to the project root.
fn project_dir_env_var(dialect: Dialect) -> Option<&'static str> {
    match dialect {
        Dialect::Claude => Some("CLAUDE_PROJECT_DIR"),
        // Codex/Copilot/Droid pass cwd in the payload; no dedicated env var
        // is documented for them.
        _ => None,
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn nested_str(v: &Value, path: &[&str]) -> Option<String> {
    let mut cur = v;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn nested_i64(v: &Value, path: &[&str]) -> Option<i64> {
    let mut cur = v;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.as_i64()
}

/// Exit code from `tool_response.exitCode` / `exit_code`, tolerating both
/// number and string encodings.
fn response_exit_code(input: &Value) -> i64 {
    for root in ["tool_response", "toolResult", "tool_output"] {
        let Some(resp) = input.get(root) else {
            continue;
        };
        for key in ["exitCode", "exit_code"] {
            if let Some(v) = resp.get(key) {
                if let Some(n) = v.as_i64() {
                    return n;
                }
                if let Some(s) = v.as_str() {
                    if let Ok(n) = s.trim().parse() {
                        return n;
                    }
                }
            }
        }
    }
    0
}

/// First non-empty string among the response object's `<keys>`.
fn response_str(input: &Value, keys: &[&str]) -> String {
    for root in ["tool_response", "toolResult", "tool_output"] {
        let Some(resp) = input.get(root) else {
            continue;
        };
        for key in keys {
            if let Some(s) = resp.get(*key).and_then(Value::as_str) {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    String::new()
}

/// Session IDs become temp-file names — keep them filesystem-safe.
fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Walk up from the project dir looking for `.axil/memory.axil`.
fn find_db(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        let candidate = d.join(".axil").join("memory.axil");
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = d.parent();
    }
    None
}

/// A path with forward slashes, so stored paths match the structural index
/// on every platform.
fn slash_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// `p` with `.` components dropped and each `..` folded into its parent,
/// without touching the filesystem (the file may not exist yet). A `..` at
/// the root stays at the root.
fn normalize_lexically(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out
}

/// `p` relative to `root` when the plain prefix check missed only because
/// one side goes through a symlink (on macOS `/tmp` is `/private/tmp`). The
/// file, and even its directory, may not exist yet (a pre-edit event, a new
/// file in a new directory), so the deepest ancestor that exists is resolved
/// and the rest appended.
fn strip_resolved(p: &Path, root: &Path) -> Option<PathBuf> {
    if !p.is_absolute() {
        return None;
    }
    let root = std::fs::canonicalize(root).ok()?;
    let mut existing = p;
    let mut missing = Vec::new();
    let resolved = loop {
        if let Ok(resolved) = std::fs::canonicalize(existing) {
            break resolved;
        }
        missing.push(existing.file_name()?);
        existing = existing.parent()?;
    };
    let full = missing
        .iter()
        .rev()
        .fold(resolved, |dir, name| dir.join(name));
    full.strip_prefix(&root).ok().map(Path::to_path_buf)
}

/// Whether `rel` (relative to `root`) lies in an agent worktree,
/// `.claude/worktrees/<name>/`, that the session launched from `launch`
/// does not run in. The innermost such worktree owns the file, so a session
/// running in a worktree still counts its own edits there but not those in
/// a worktree nested inside it.
fn in_foreign_worktree(rel: &Path, root: &Path, launch: &Path) -> bool {
    let parts: Vec<_> = rel.components().collect();
    let owner = (0..parts.len())
        .rev()
        .find(|&i| {
            parts[i].as_os_str() == ".claude"
                && parts
                    .get(i + 1)
                    .is_some_and(|c| c.as_os_str() == "worktrees")
                && i + 2 < parts.len()
        })
        .map(|i| {
            parts[..i + 3]
                .iter()
                .fold(root.to_path_buf(), |dir, c| dir.join(c))
        });
    owner.is_some_and(|worktree| !launch.starts_with(worktree))
}

/// Skip non-code paths: logs, lockfiles, build artifacts, the DB itself.
fn is_skipped_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    p.contains(".axil")
        || p.ends_with(".lock")
        || p.ends_with(".log")
        || p.contains("/node_modules/")
        || p.contains("/target/")
        || p.contains("/.git/")
}

/// Detect a broad repo search and extract what it is looking for.
/// Returns (is_repo_search, query).
///
/// Only a command in its own right counts: the first command of a pipeline,
/// or one joined by `&&`, `||`, `;` or `&`. A `grep` that filters another
/// command's output is not repo discovery, and heredoc bodies are ignored.
/// The query is the search tool's own pattern argument, never whatever
/// string happens to be quoted first in the command. `ls` and `tree` count
/// as discovery but carry no query.
fn detect_repo_search(cmd: &str) -> (bool, String) {
    let mut discovery = false;
    for words in primary_commands(&strip_heredoc_bodies(cmd)) {
        let words = skip_wrappers(&words);
        let Some(first) = words.first() else {
            continue;
        };
        let tool = first.rsplit('/').next().unwrap_or(first);
        let args = &words[1..];
        let query = match tool {
            "git" if args.first().map(String::as_str) == Some("grep") => {
                grep_pattern(&args[1..], GREP_VALUE_FLAGS)
            }
            "grep" | "egrep" | "fgrep" => grep_pattern(args, GREP_VALUE_FLAGS),
            "rg" => grep_pattern(args, RG_VALUE_FLAGS),
            "fd" | "fdfind" => args.iter().find(|a| !a.starts_with('-')).cloned(),
            "find" => find_name(args),
            "ls" | "tree" => {
                discovery = true;
                continue;
            }
            _ => continue,
        };
        let query = query.map(|p| pattern_to_query(&p)).unwrap_or_default();
        return (true, query);
    }
    (discovery, String::new())
}

/// Options that take a separate value argument, per search tool. A value
/// is never the pattern (`grep -A 3 foo` searches for `foo`).
const GREP_VALUE_FLAGS: &[&str] = &[
    "-e",
    "-f",
    "-m",
    "-A",
    "-B",
    "-C",
    "-d",
    "-D",
    "--regexp",
    "--file",
    "--max-count",
    "--context",
    "--after-context",
    "--before-context",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--label",
];
const RG_VALUE_FLAGS: &[&str] = &[
    "-e",
    "-f",
    "-g",
    "-t",
    "-T",
    "-A",
    "-B",
    "-C",
    "-m",
    "-M",
    "-j",
    "-r",
    "-E",
    "-d",
    "--regexp",
    "--file",
    "--glob",
    "--iglob",
    "--type",
    "--type-not",
    "--type-add",
    "--max-count",
    "--max-columns",
    "--threads",
    "--replace",
    "--encoding",
    "--sort",
    "--sortr",
    "--colors",
    "--context",
    "--after-context",
    "--before-context",
    "--max-depth",
];

/// The pattern of a grep-like command: an explicit `-e`/`--regexp`, or else
/// the first argument that is neither an option nor an option's value.
fn grep_pattern(args: &[String], value_flags: &[&str]) -> Option<String> {
    let mut iter = args.iter();
    let mut first_positional = None;
    while let Some(arg) = iter.next() {
        if arg == "--" {
            return first_positional.or_else(|| iter.next().cloned());
        }
        if arg == "-e" || arg == "--regexp" {
            return iter.next().cloned();
        }
        if let Some(p) = arg.strip_prefix("--regexp=") {
            return Some(p.to_string());
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if value_flags.contains(&arg.as_str()) {
                iter.next();
            }
            continue;
        }
        first_positional.get_or_insert_with(|| arg.clone());
    }
    first_positional
}

/// `find -name <glob>` (or `-iname`/`-path`), when the glob names something
/// more specific than a file extension.
fn find_name(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if matches!(arg.as_str(), "-name" | "-iname" | "-path" | "-ipath") {
            let name = iter.next()?.replace(['*', '?'], " ");
            let name = name.trim();
            return (!name.is_empty() && !name.starts_with('.')).then(|| name.to_string());
        }
    }
    None
}

/// Turn a search pattern into search words: alternatives (`a\|b`, `a|b`)
/// become separate words, regex syntax becomes spaces, and at most three
/// alternatives are kept.
fn pattern_to_query(pattern: &str) -> String {
    let alternatives = pattern.split("\\|").flat_map(|a| a.split('|'));
    let words: Vec<String> = alternatives
        .map(|alt| {
            let mut out = String::new();
            let mut chars = alt.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    // An escape: `\b`, `\w`, `\(` and friends are regex syntax,
                    // but an escaped `.`, `_`, `-`, `/` or `:` is part of a name.
                    '\\' => match chars.next() {
                        Some(e @ ('.' | '_' | '-' | '/' | ':')) => out.push(e),
                        Some(_) => out.push(' '),
                        None => {}
                    },
                    '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' => {
                        out.push(' ')
                    }
                    '.' if matches!(chars.peek(), Some('*' | '+' | '?')) => out.push(' '),
                    _ => out.push(c),
                }
            }
            out.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .filter(|w| !w.is_empty())
        .take(3)
        .collect();
    words.join(" ")
}

/// Cut heredoc bodies: everything after the line holding the `<<` belongs
/// to that command's stdin, not to the shell command line.
fn strip_heredoc_bodies(cmd: &str) -> String {
    match cmd.find("<<") {
        Some(at) => match cmd[at..].find('\n') {
            Some(nl) => cmd[..at + nl].to_string(),
            None => cmd.to_string(),
        },
        None => cmd.to_string(),
    }
}

/// Split a command line into its commands, as word lists, keeping only the
/// ones that are not the receiving end of a pipe. Quotes and backslash
/// escapes are honoured; `(`/`)` also separate commands (subshells).
fn primary_commands(cmd: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut piped = false;
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();

    let mut end_command = |words: &mut Vec<String>, piped: bool| {
        if !piped && !words.is_empty() {
            commands.push(std::mem::take(words));
        }
        words.clear();
    };

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            match c {
                c if c == q => quote = None,
                // In double quotes a backslash escapes only these; before
                // anything else it is kept, as the shell keeps it.
                '\\' if q == '"' => match chars.peek() {
                    Some('$' | '`' | '"' | '\\' | '\n') => word.push(chars.next().unwrap_or('\\')),
                    _ => word.push('\\'),
                },
                _ => word.push(c),
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_word = true;
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    word.push(n);
                    in_word = true;
                }
            }
            c if c.is_whitespace() && c != '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '|' | '&' | ';' | '\n' | '(' | ')' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
                // `||` and `&&` are one operator; a lone `|` pipes into the
                // next command, which then isn't primary.
                let doubled = matches!(c, '|' | '&') && chars.peek() == Some(&c);
                if doubled {
                    chars.next();
                }
                end_command(&mut words, piped);
                piped = c == '|' && !doubled;
            }
            _ => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    end_command(&mut words, piped);
    commands
}

/// Drop `VAR=value` prefixes and command wrappers (`rtk proxy`, `time`,
/// `sudo`, …) so the real command comes first.
fn skip_wrappers(words: &[String]) -> Vec<String> {
    let mut rest = words;
    loop {
        match rest.first().map(String::as_str) {
            Some(w) if w.contains('=') && !w.starts_with('-') && !w.starts_with('=') => {
                rest = &rest[1..];
            }
            Some("rtk") if rest.get(1).map(String::as_str) == Some("proxy") => rest = &rest[2..],
            Some("rtk" | "command" | "time" | "sudo" | "nice" | "nohup" | "env") => {
                rest = &rest[1..];
            }
            _ => return rest.to_vec(),
        }
    }
}

/// First double-quoted arg, then first single-quoted arg.
fn first_quoted_arg(cmd: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let mut parts = cmd.split(quote);
        parts.next()?; // text before the first quote
        if let Some(inner) = parts.next() {
            if !inner.is_empty() {
                return Some(inner.to_string());
            }
        }
    }
    None
}

/// Queries that look like code (identifiers, paths, Rust keywords) route to
/// the structural index; natural language goes to full-text search.
fn is_code_like_query(q: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "fn ", "impl ", "struct ", "trait ", "pub ", "async ", "mod ", "use ",
    ];
    if PREFIXES.iter().any(|p| q.starts_with(p)) {
        return true;
    }
    if q.contains('_') || q.contains("::") {
        return true;
    }
    // camelCase / mixedCase: a lowercase letter immediately followed by uppercase.
    q.as_bytes()
        .windows(2)
        .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}

/// Empty-result sniffer for axil read commands: blank stdout, a JSON empty
/// array, or the textual sentinels axil prints.
fn is_empty_axil_output(out: &str) -> bool {
    let t = out.trim();
    t.is_empty()
        || t == "[]"
        || t == "(no results)"
        || t.starts_with("(no code proxies matched")
        || t.starts_with("(no matches)")
}

/// Whether `token` is shaped like a record id (a ULID: 26 Crockford base32
/// characters).
fn is_record_id(token: &str) -> bool {
    token.len() == 26
        && token
            .chars()
            .all(|c| c.is_ascii_digit() || (c.is_ascii_uppercase() && !"ILOU".contains(c)))
}

/// The record id a `<context>` block line ends with (`… (id=01K…)`).
fn context_line_id(line: &str) -> Option<&str> {
    let rest = line.trim_end().strip_suffix(')')?;
    let id = &rest[rest.rfind("(id=")? + 4..];
    is_record_id(id).then_some(id)
}

/// A recall `<context>` block without the memory lines whose record is in
/// `seen`, and without a section heading left with no line under it. Its
/// warnings (an Engine that could not be attached, say) always stay, so a
/// block whose memories were all injected comes back with only its warnings.
/// Returns the block and the ids it still shows, or `None` when nothing new
/// and no warning is left. A block with no memory line at all passes through
/// as is.
fn unseen_context_block(block: &str, seen: &HashSet<String>) -> Option<(String, Vec<String>)> {
    let lines: Vec<&str> = block.lines().collect();
    let ids: Vec<Option<&str>> = lines.iter().map(|l| context_line_id(l)).collect();
    if ids.iter().all(Option::is_none) {
        return Some((block.to_string(), Vec::new()));
    }
    let unseen = |id: &Option<&str>| id.is_some_and(|id| !seen.contains(id));
    let fresh: Vec<String> = ids
        .iter()
        .filter(|id| unseen(id))
        .flatten()
        .map(|id| id.to_string())
        .collect();
    let warns = lines
        .iter()
        .any(|l| l.trim_start().starts_with("# Warning:"));
    if fresh.is_empty() && !warns {
        return None;
    }
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let keep = match ids[i] {
            Some(_) => unseen(&ids[i]),
            None if matches!(line.trim(), "# Relevant code" | "# Related memories") => lines
                [i + 1..]
                .iter()
                .zip(&ids[i + 1..])
                .take_while(|(l, _)| !l.trim_start().starts_with(['#', '<']))
                .any(|(_, id)| unseen(id)),
            None => true,
        };
        if keep {
            kept.push(line);
        }
    }
    let mut text = kept.join("\n");
    if block.ends_with('\n') {
        text.push('\n');
    }
    Some((text, fresh))
}

/// An `axil fts --format table` listing without the rows whose record is in
/// `seen`; the header and its rule stay. A row's record id is its last
/// id-shaped word: the `id` column follows `data`, and `score` and `table`
/// never look like one. Returns the listing and the ids it still shows, or
/// `None` when no row is left.
fn unseen_table_rows(table: &str, seen: &HashSet<String>) -> Option<(String, Vec<String>)> {
    let mut lines = table.lines();
    let header: Vec<&str> = lines.by_ref().take(2).collect();
    let mut rows = Vec::new();
    let mut fresh = Vec::new();
    for row in lines.filter(|l| !l.trim().is_empty()) {
        let id = row.split_whitespace().filter(|w| is_record_id(w)).last();
        if let Some(id) = id {
            if seen.contains(id) {
                continue;
            }
            fresh.push(id.to_string());
        }
        rows.push(row);
    }
    if rows.is_empty() {
        return None;
    }
    Some(([header, rows].concat().join("\n"), fresh))
}

/// `axil code-search --json` hits rendered the way the plain output prints
/// them, one `path:line symbol — why` line each with its record id added
/// (`(id=…)`, for `axil get`), leaving out the hits whose record is in
/// `seen`. Returns the lines and their ids, or `None` when no
/// hit is left.
fn unseen_code_hits(json: &str, seen: &HashSet<String>) -> Option<(String, Vec<String>)> {
    let hits: Vec<Value> = serde_json::from_str(json.trim()).ok()?;
    let mut lines = Vec::new();
    let mut fresh = Vec::new();
    for hit in &hits {
        let id = hit.get("id").and_then(Value::as_str).unwrap_or("");
        if seen.contains(id) {
            continue;
        }
        let path = hit.get("path").and_then(Value::as_str);
        let line = crate::code_hit_line(
            path,
            hit.get("line_start").and_then(Value::as_u64),
            hit.get("symbol").and_then(Value::as_str),
            id,
            hit.get("why").and_then(Value::as_str),
        );
        // Without a path the pointer already is the id.
        lines.push(if path.is_some() && !id.is_empty() {
            format!("{line} (id={id})")
        } else {
            line
        });
        if !id.is_empty() {
            fresh.push(id.to_string());
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some((lines.join("\n"), fresh))
}

/// One `recall-for-file` result as a pre-edit bullet. A memory hit brings
/// its `line`, the same bounded per-table rendering the prompt hook's block
/// uses (an error's fix and cause, a decision's reason); other rows fall back
/// to their `summary`, collapsed to one line and cut to the same bound. Rows
/// with neither, such as the related-files and impact entries, are left out
/// rather than shown blank. A row about a function says which. A row that is a
/// record ends with its id (`(id=…)`), for `axil get`.
fn file_memory_line(row: &Value) -> Option<String> {
    let text = ["line", "summary"]
        .iter()
        .filter_map(|k| row.get(*k).and_then(Value::as_str))
        .map(crate::collapse_whitespace)
        .find(|s| !s.is_empty())?;
    let label = ["table", "match"]
        .iter()
        .find_map(|k| row.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let symbol = row
        .get("symbol")
        .and_then(Value::as_str)
        .map(|symbol| format!(" about {symbol}"))
        .unwrap_or_default();
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .map(|id| format!(" (id={id})"))
        .unwrap_or_default();
    Some(format!(
        "  • [{label}{symbol}] {}{id}",
        crate::truncate_str(&text, crate::CONTEXT_LINE_MAX_BYTES)
    ))
}

/// The axil subcommands a command line runs, in order: for each `axil`
/// word (or a path ending in it), the first word after it that is neither
/// an option nor a global option's value (`axil --db x store` is `store`).
fn axil_subcommands(cmd: &str) -> Vec<String> {
    const VALUE_OPTIONS: &[&str] = &["--db", "--format", "--agent"];
    let mut found = Vec::new();
    for words in primary_commands(&strip_heredoc_bodies(cmd)) {
        let words = skip_wrappers(&words);
        let mut iter = words.iter();
        while let Some(word) = iter.next() {
            let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
            if base != "axil" && base != "axil.exe" {
                continue;
            }
            while let Some(next) = iter.next() {
                if VALUE_OPTIONS.contains(&next.as_str()) {
                    iter.next();
                } else if !next.starts_with('-') {
                    found.push(next.clone());
                    break;
                }
            }
        }
    }
    found
}

/// True when the command line itself runs `git commit` (as a command, not
/// text inside a heredoc, an echo or a commit message).
fn runs_git_commit(cmd: &str) -> bool {
    primary_commands(&strip_heredoc_bodies(cmd))
        .iter()
        .any(|words| {
            let words = skip_wrappers(words);
            let mut rest = words.iter().map(String::as_str);
            if rest.next() != Some("git") {
                return false;
            }
            // Skip git's own options: `git -C dir commit`, `git -c k=v commit`.
            while let Some(word) = rest.next() {
                match word {
                    "-C" | "-c" => {
                        rest.next();
                    }
                    w if w.starts_with('-') => {}
                    w => return w == "commit",
                }
            }
            false
        })
}

/// Manifests and lockfiles `axil deps` reads, across its five ecosystems.
fn is_dependency_manifest(path: &str) -> bool {
    const NAMES: &[&str] = &[
        "Cargo.toml",
        "Cargo.lock",
        "package.json",
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "pyproject.toml",
        "uv.lock",
        "poetry.lock",
        "Pipfile.lock",
        "go.mod",
        "pom.xml",
    ];
    let p = path.replace('\\', "/");
    let vendored = p.contains("/node_modules/") || p.contains("/target/") || p.contains("/.git/");
    let name = p.rsplit('/').next().unwrap_or(&p);
    !vendored && NAMES.contains(&name)
}

/// The first axil subcommand of a command line, or "".
fn extract_axil_subcmd(cmd: &str) -> String {
    axil_subcommands(cmd).into_iter().next().unwrap_or_default()
}

/// Subcommands that write the agent's knowledge (the store heartbeat).
const STORE_SUBCOMMANDS: &[&str] = &[
    "store",
    "observe",
    "believe",
    "checkpoint",
    "remember",
    "resolve",
    "know",
];
/// Subcommands that read memory; any of them satisfies the search gate.
const RECALL_SUBCOMMANDS: &[&str] = &[
    "recall",
    "boot",
    "recall-for-file",
    "recall-for-entity",
    "code-search",
    "code-context",
    "fts",
    "ask",
    "search",
    "know-about",
    "dep-docs",
];

/// Truncate to at most `max` bytes without splitting a UTF-8 char.
fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// FNV-1a 64 — stable, dependency-free hash for sentinel filenames.
fn fnv1a(s: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:x}")
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Append one line with a single write, so concurrent appenders (parallel
/// hooks bumping a counter) never interleave or lose each other's lines.
fn append_line(path: &Path, line: &str) {
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// Put a background child in its own process group, so a harness that kills
/// the hook's whole group on timeout doesn't take the child with it.
fn own_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

fn run_capture(cmd: &mut Command) -> Option<String> {
    let out = cmd.stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// [`run_capture`] for a child that must be done by `until`: past it the
/// child is killed, and nothing is captured.
pub(crate) fn run_capture_until(cmd: &mut Command, until: Instant) -> Option<String> {
    use std::io::Read as _;
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?.ok()?;
                if !status.success() {
                    return None;
                }
                return Some(String::from_utf8_lossy(&out).into_owned());
            }
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn run_capture_stdin(cmd: &mut Command, stdin_bytes: &[u8]) -> Option<String> {
    use std::io::Write as _;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_bytes);
    }
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A context for `project` whose session files live in `tmp`, with no
    /// database, so nothing is enqueued or spawned.
    fn edit_ctx(project: &Path, tmp: &Path) -> HookCtx {
        edit_ctx_with_db(project, None, tmp)
    }

    /// Like [`edit_ctx`], writing to `db`. The file need not exist: the
    /// edits these tests log enqueue nothing.
    fn edit_ctx_with_db(project: &Path, db: Option<PathBuf>, tmp: &Path) -> HookCtx {
        let sid = "edit-log-test".to_string();
        HookCtx {
            dialect: Dialect::Claude,
            event: HookEvent {
                kind: EventKind::PostTool,
                session_id: sid.clone(),
                cwd: None,
                prompt: None,
                stop_hook_active: false,
                tool: None,
            },
            until: Instant::now() + Duration::from_secs(60),
            sid: sid.clone(),
            project_dir: project.to_path_buf(),
            exe: PathBuf::from("axil"),
            db,
            tmp: tmp.to_path_buf(),
            files: SessionFiles {
                tmp: tmp.to_path_buf(),
                sid,
            },
            table_index_left: std::sync::OnceLock::new(),
        }
    }

    /// A session's close carries when it last edited a file, which is what
    /// tells edits made after a checkpoint from the session closing after it.
    #[test]
    fn a_sessions_close_carries_when_it_last_edited() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let db = data.path().join("memory.axil");
        let mut ctx = edit_ctx_with_db(project.path(), Some(db.clone()), session.path());
        // No drainer: the job stays where it was queued.
        ctx.exe = data.path().join("no-such-axil");
        ctx.post_edit_log("src/lib.rs", None).unwrap();
        let edited = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let manifest = std::fs::File::options()
            .write(true)
            .open(ctx.sfile("manifest"))
            .unwrap();
        manifest.set_modified(edited).unwrap();
        drop(manifest);

        ctx.flush_session(&ctx.files);
        let queued = queue_files(&queue_dir(&db), "job");
        assert_eq!(queued.len(), 1, "{queued:?}");
        let job = std::fs::read_to_string(&queued[0]).unwrap();
        let job: Value = serde_json::from_str(&job).unwrap();
        assert_eq!(job["last_edit_at"], "2023-11-14T22:13:20+00:00", "{job}");
    }

    #[test]
    fn edits_outside_the_project_are_not_logged() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let ctx = edit_ctx(project.path(), session.path());

        let outside = scratch.path().join("notes.md");
        ctx.post_edit_log(outside.to_str().unwrap(), Some("scratch text"))
            .unwrap();

        assert!(ctx.files.manifest_lines().is_empty());
        assert!(!ctx.sfile("content").exists(), "no snippet either");
    }

    #[test]
    fn edits_in_agent_worktrees_are_not_logged() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let ctx = edit_ctx(project.path(), session.path());

        let worktree = project.path().join(".claude/worktrees/agent-1/src/lib.rs");
        ctx.post_edit_log(worktree.to_str().unwrap(), None).unwrap();
        ctx.post_edit_log(".claude/worktrees/agent-1/src/main.rs", None)
            .unwrap();
        ctx.post_edit_log("./.claude/worktrees/agent-1/README.md", None)
            .unwrap();

        assert!(ctx.files.manifest_lines().is_empty());
    }

    #[test]
    fn edits_in_the_project_are_logged_relative() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let ctx = edit_ctx(project.path(), session.path());

        let file = project.path().join("src/lib.rs");
        ctx.post_edit_log(file.to_str().unwrap(), Some("fn main() {}"))
            .unwrap();
        ctx.post_edit_log("src/main.rs", None).unwrap();
        // A settings file under .claude/ is the project's, not a worktree's.
        let settings = project.path().join(".claude/settings.json");
        ctx.post_edit_log(settings.to_str().unwrap(), None).unwrap();

        assert_eq!(
            ctx.files.manifest_lines(),
            vec!["src/lib.rs", "src/main.rs", ".claude/settings.json"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn edits_through_a_symlinked_project_dir_are_logged_relative() {
        let real = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let link = links.path().join("project");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        std::fs::create_dir(real.path().join("src")).unwrap();
        let ctx = edit_ctx(&link, session.path());

        // The harness names the project by its link, the edit by its real
        // path; the file itself does not exist yet, nor, for the second, its
        // directory.
        let real_root = std::fs::canonicalize(real.path()).unwrap();
        let file = real_root.join("src/new.rs");
        ctx.post_edit_log(file.to_str().unwrap(), None).unwrap();
        let deep = real_root.join("new/dir/mod.rs");
        ctx.post_edit_log(deep.to_str().unwrap(), None).unwrap();
        // And the other way round: the edit through the link.
        let via_link = link.join("new/other.rs");
        let real_ctx = edit_ctx(&real_root, session.path());
        real_ctx
            .post_edit_log(via_link.to_str().unwrap(), None)
            .unwrap();

        assert_eq!(
            ctx.files.manifest_lines(),
            vec!["src/new.rs", "new/dir/mod.rs", "new/other.rs"]
        );
    }

    #[test]
    fn edits_that_escape_the_project_or_name_a_directory_are_not_logged() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let ctx = edit_ctx(project.path(), session.path());

        ctx.post_edit_log("../other/src/lib.rs", None).unwrap();
        ctx.post_edit_log("src/../../other/x.rs", None).unwrap();
        ctx.post_edit_log(project.path().to_str().unwrap(), None)
            .unwrap();
        let dir = project.path().join("src");
        std::fs::create_dir(&dir).unwrap();
        ctx.post_edit_log(dir.to_str().unwrap(), None).unwrap();

        assert!(ctx.files.manifest_lines().is_empty());
    }

    #[test]
    fn edits_anywhere_in_the_axil_project_count_from_a_subdir_launch() {
        let root = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let sub = root.path().join("sub");
        let db = root.path().join(".axil/memory.axil");
        // A monorepo session started in `sub/`: `find_db` walked up to the
        // database at the repo root, so the whole repo is the project.
        let ctx = edit_ctx_with_db(&sub, Some(db), session.path());

        let readme = root.path().join("README.md");
        ctx.post_edit_log(readme.to_str().unwrap(), None).unwrap();
        ctx.post_edit_log(sub.join("a.rs").to_str().unwrap(), None)
            .unwrap();
        ctx.post_edit_log("b.rs", None).unwrap();
        ctx.post_edit_log("../docs/c.md", None).unwrap();
        // Still not the project's: outside it, or in an agent worktree.
        ctx.post_edit_log(scratch.path().join("x.rs").to_str().unwrap(), None)
            .unwrap();
        let worktree = root.path().join(".claude/worktrees/agent-1/src/lib.rs");
        ctx.post_edit_log(worktree.to_str().unwrap(), None).unwrap();

        assert_eq!(
            ctx.files.manifest_lines(),
            vec!["README.md", "sub/a.rs", "sub/b.rs", "docs/c.md"]
        );
    }

    #[test]
    fn a_session_running_in_a_worktree_logs_its_own_edits() {
        let root = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let own = root.path().join(".claude/worktrees/me");
        let db = root.path().join(".axil/memory.axil");
        let ctx = edit_ctx_with_db(&own, Some(db), session.path());

        ctx.post_edit_log(own.join("src/a.rs").to_str().unwrap(), None)
            .unwrap();
        ctx.post_edit_log("src/b.rs", None).unwrap();
        ctx.post_edit_log(root.path().join("src/main.rs").to_str().unwrap(), None)
            .unwrap();
        // Another agent's worktree, and one nested in this session's own.
        let other = root.path().join(".claude/worktrees/other/src/c.rs");
        ctx.post_edit_log(other.to_str().unwrap(), None).unwrap();
        let nested = own.join(".claude/worktrees/sub-agent/src/d.rs");
        ctx.post_edit_log(nested.to_str().unwrap(), None).unwrap();

        assert_eq!(
            ctx.files.manifest_lines(),
            vec![
                ".claude/worktrees/me/src/a.rs",
                ".claude/worktrees/me/src/b.rs",
                "src/main.rs"
            ]
        );
    }

    #[test]
    fn foreign_worktrees() {
        let root = Path::new("/repo");
        let main = Path::new("/repo");
        let in_tree = Path::new("/repo/.claude/worktrees/me");
        for (rel, launch, foreign) in [
            ("src/main.rs", main, false),
            (".claude/settings.json", main, false),
            (".claude/worktrees/agent-1/src/lib.rs", main, true),
            (".claude/worktrees/me/src/lib.rs", in_tree, false),
            (
                ".claude/worktrees/me/.claude/worktrees/x/a.rs",
                in_tree,
                true,
            ),
            (".claude/worktrees/other/a.rs", in_tree, true),
            ("src/main.rs", in_tree, false),
        ] {
            assert_eq!(
                in_foreign_worktree(Path::new(rel), root, launch),
                foreign,
                "{rel} from {}",
                launch.display()
            );
        }
    }

    #[test]
    fn lexical_normalization() {
        for (raw, want) in [
            ("/a/./b/../c", "/a/c"),
            ("/a/b/../../..", "/"),
            ("a/../../b", "../b"),
            ("./x", "x"),
        ] {
            assert_eq!(
                normalize_lexically(Path::new(raw)),
                Path::new(want),
                "{raw}"
            );
        }
    }

    #[test]
    fn skipped_paths_cover_artifacts_and_db() {
        for p in [
            "/repo/.axil/memory.axil",
            "/repo/db.axil.vec",
            "/repo/Cargo.lock",
            "/repo/build.log",
            "/repo/node_modules/x/index.js",
            "/repo/target/debug/axil",
            "/repo/.git/HEAD",
            r"C:\repo\target\debug\foo.rs",
        ] {
            assert!(is_skipped_path(p), "{p} should be skipped");
        }
        for p in ["/repo/src/main.rs", "/repo/docs/guide.md"] {
            assert!(!is_skipped_path(p), "{p} should not be skipped");
        }
    }

    #[test]
    fn repo_search_detection_and_query_extraction() {
        let search = |cmd: &str| detect_repo_search(cmd);
        assert_eq!(
            search(r#"rg "hnsw recall" src/"#),
            (true, "hnsw recall".into())
        );
        assert_eq!(
            search("grep -r 'adaptive_ef' crates/"),
            (true, "adaptive_ef".into())
        );
        assert_eq!(
            search("git grep install_agent_integrations"),
            (true, "install_agent_integrations".into())
        );
        assert_eq!(search("ls -la src/"), (true, String::new()));
        assert!(!search("cargo test --workspace").0);
        // Token-aware: substrings of other words must not trigger.
        assert!(!search("cargo run --example energy").0);
        assert!(!search("pgrep axil").0);
    }

    /// The query is the search tool's own pattern, never the first quoted
    /// string anywhere in the command.
    #[test]
    fn repo_search_query_is_the_tools_pattern() {
        let query = |cmd: &str| detect_repo_search(cmd).1;
        // A label echoed before the search.
        assert_eq!(
            query(r#"echo "== BGE prefix" && rg -n "embed_query" crates/"#),
            "embed_query"
        );
        // Option values are not the pattern.
        assert_eq!(query("grep -A 3 -m 5 fn_name src/lib.rs"), "fn_name");
        assert_eq!(query("rg -g '*.rs' -t rust HookCtx"), "HookCtx");
        assert_eq!(query("grep -e needle -r ."), "needle");
        // Wrappers and absolute paths.
        assert_eq!(
            query(r#"rtk proxy grep -n "record_slow_query" crates/"#),
            "record_slow_query"
        );
        assert_eq!(query("/usr/bin/grep -rn open_err crates/"), "open_err");
        // Alternations become words; regex syntax is dropped.
        assert_eq!(
            query(r#"grep -n "fn attach_detected_engines\|fn open_with_all_detected" main.rs"#),
            "fn attach_detected_engines fn open_with_all_detected"
        );
        assert_eq!(query(r#"rg "^pub fn \w+_probe\(" src"#), "pub fn _probe");
        // find: a specific name counts; an extension glob does not.
        assert_eq!(query("find . -name '*hook_brain*'"), "hook_brain");
        assert_eq!(
            detect_repo_search("find . -name '*.rs'"),
            (true, String::new())
        );
    }

    #[test]
    fn git_commit_is_detected_only_as_a_command() {
        assert!(runs_git_commit("git commit -m 'fix'"));
        assert!(runs_git_commit("git add a && git commit -q -F -"));
        assert!(runs_git_commit("git -C repo commit --amend --no-edit"));
        assert!(!runs_git_commit("git log --oneline -3"));
        assert!(!runs_git_commit(r#"echo "run git commit next""#));
        assert!(!runs_git_commit("cat <<'EOF'\ngit commit -m x\nEOF"));
        assert!(!runs_git_commit("grep -n 'git commit' notes.md"));
    }

    #[test]
    fn repo_search_ignores_filters_and_heredocs() {
        // grep filtering another command's output is not repo discovery.
        assert!(!detect_repo_search("cargo test 2>&1 | grep FAILED").0);
        assert!(!detect_repo_search("git log --oneline | head -5").0);
        // A heredoc body can hold anything; only the command line counts.
        let heredoc = "python3 - <<'EOF'\np = \"crates/axil-core/src/db.rs\"\nrg foo\nEOF";
        assert!(!detect_repo_search(heredoc).0);
        // A search after `&&` or `;` is still a command of its own.
        assert_eq!(
            detect_repo_search("cd crates && rg -l Busy"),
            (true, "Busy".into())
        );
        assert_eq!(
            detect_repo_search("cargo check; grep -rn DrainLock src"),
            (true, "DrainLock".into())
        );
    }

    #[test]
    fn code_like_query_routing() {
        for q in [
            "fn adaptive_ef",
            "install_agent_integrations",
            "axil_core::boot",
            "HookCtx",
            "camelCaseName",
        ] {
            assert!(is_code_like_query(q), "{q} should be code-like");
        }
        for q in ["hnsw recall quality", "release workflow macos"] {
            assert!(!is_code_like_query(q), "{q} should be prose");
        }
    }

    const ID_A: &str = "01M42C1J287BWJQYJDZH24733S";
    const ID_B: &str = "01M42C1HC7RC9C3JZ2TMTYY56M";
    const ID_C: &str = "01M3FDZA7RFDGRKCD6546V2NGK";

    fn seen(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn block() -> String {
        format!(
            "<context source=\"axil\">\n  # Relevant code\n  [code] src/a.rs:3 run — matched code proxy (id={ID_C})\n  # Related memories\n  [decisions] pool size is 32 (id={ID_A})\n  [errors] broker timed out → retry (id={ID_B})\n  # Tools (Bash): axil store [table] '{{...}}' | axil recall \"[query]\" | axil boot\n</context>\n"
        )
    }

    #[test]
    fn context_block_drops_injected_records_and_empty_headings() {
        let (text, fresh) = unseen_context_block(&block(), &seen(&[ID_A, ID_C])).unwrap();
        assert_eq!(fresh, vec![ID_B.to_string()]);
        assert!(text.contains(ID_B) && !text.contains(ID_A) && !text.contains(ID_C));
        assert!(!text.contains("# Relevant code"), "{text}");
        assert!(text.contains("# Related memories") && text.contains("# Tools"));
        assert!(text.starts_with("<context") && text.ends_with("</context>\n"));

        assert_eq!(
            unseen_context_block(&block(), &seen(&[ID_A, ID_B, ID_C])),
            None
        );
        let (all, fresh) = unseen_context_block(&block(), &HashSet::new()).unwrap();
        assert_eq!(all, block());
        assert_eq!(fresh.len(), 3);
    }

    #[test]
    fn context_block_keeps_its_warning_when_every_memory_was_injected() {
        let warned = block().replacen(
            "<context source=\"axil\">\n",
            "<context source=\"axil\">\n  # Warning: vector engine unavailable\n",
            1,
        );
        let (text, fresh) = unseen_context_block(&warned, &seen(&[ID_A, ID_B, ID_C])).unwrap();
        assert!(fresh.is_empty());
        assert!(
            text.contains("# Warning: vector engine unavailable"),
            "{text}"
        );
        for gone in [ID_A, ID_B, ID_C, "# Relevant code", "# Related memories"] {
            assert!(!text.contains(gone), "{gone} should be gone: {text}");
        }
        assert!(text.starts_with("<context") && text.ends_with("</context>\n"));
    }

    #[test]
    fn context_block_without_memories_passes_through() {
        let warning =
            "<context source=\"axil\">\n  # Warning: vector engine unavailable\n</context>\n";
        assert_eq!(
            unseen_context_block(warning, &seen(&[ID_A])),
            Some((warning.to_string(), Vec::new()))
        );
    }

    #[test]
    fn fts_table_drops_injected_rows() {
        let table = format!(
            "created_at  data  id  score  table\n----------  ----  --  -----  -----\n2026-10-04T02:31:45Z  {{\"ref\":\"{ID_B}\"}}  {ID_A}  0.99  decisions\n2026-10-04T02:31:44Z  {{\"summary\":\"x\"}}  {ID_B}  0.86  decisions\n"
        );
        // The first row mentions ID_B in its data, but its record is ID_A.
        let (rows, fresh) = unseen_table_rows(&table, &seen(&[ID_B])).unwrap();
        assert_eq!(fresh, vec![ID_A.to_string()]);
        assert_eq!(rows.lines().count(), 3, "{rows}");
        assert!(rows.starts_with("created_at"));
        assert_eq!(unseen_table_rows(&table, &seen(&[ID_A, ID_B])), None);
    }

    #[test]
    fn code_hits_render_like_plain_code_search_and_drop_injected() {
        let json = format!(
            r#"[{{"id":"{ID_A}","path":"src/a.rs","line_start":3,"symbol":"run","why":"matched via vector proxy"}},{{"id":"{ID_B}","path":"docs/x.md"}}]"#
        );
        let (lines, fresh) = unseen_code_hits(&json, &seen(&[ID_B])).unwrap();
        assert_eq!(
            lines,
            format!("src/a.rs:3 run — matched via vector proxy (id={ID_A})")
        );
        assert_eq!(fresh, vec![ID_A.to_string()]);
        let (lines, _) = unseen_code_hits(&json, &HashSet::new()).unwrap();
        assert_eq!(
            lines.lines().nth(1),
            Some(format!("docs/x.md — matched code proxy (id={ID_B})").as_str())
        );
        // A hit without a path shows its id as the pointer, once.
        let bare = format!(r#"[{{"id":"{ID_C}","why":"matched code proxy"}}]"#);
        let (line, _) = unseen_code_hits(&bare, &HashSet::new()).unwrap();
        assert_eq!(line, format!("{ID_C} — matched code proxy"));
        assert_eq!(unseen_code_hits(&json, &seen(&[ID_A, ID_B])), None);
    }

    /// Each dialect says in its own words what an edit replaces.
    #[test]
    fn an_edit_says_what_it_replaces() {
        let of = |tool: ToolAction| match tool {
            ToolAction::FileEdit { replaced, .. } => replaced,
            other => panic!("expected FileEdit, got {other:?}"),
        };
        let one = vec![("a();".to_string(), "b();".to_string())];
        let snake = json!({"tool_input":
            {"file_path": "a.rs", "old_string": "a();", "new_string": "b();"}});
        assert_eq!(of(claude_tool_action(&snake, "Edit")), one);
        assert_eq!(of(droid_tool_action(&snake, "Edit")), one);
        assert_eq!(of(gemini_tool_action(&snake, "edit")), one);
        let copilot = json!({"tool_input": {"path": "a.rs", "old_str": "a();", "new_str": "b();"}});
        assert_eq!(of(copilot_tool_action(&copilot, "edit")), one);
        let antigravity = json!({"toolCall": {"name": "replace_file_content", "args":
            {"TargetFile": "a.rs", "TargetContent": "a();", "ReplacementContent": "b();"}}});
        assert_eq!(of(antigravity_tool_action(&antigravity)), one);
        let whole = json!({"tool_input": {"file_path": "a.rs", "content": "b();"}});
        assert_eq!(of(claude_tool_action(&whole, "Write")), []);

        let patch = "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@ fn one\n \
            fn one() {\n-    a();\n+    b();\n\n }\n@@\n-c();\n+é();\né\n*** End of File\n\
            *** Update File: other.rs\n@@\n-d();\n*** End Patch\n";
        let codex = json!({"tool_input": {"command": patch}});
        let pair = |old: &str, new: &str| (old.to_string(), new.to_string());
        assert_eq!(
            of(codex_tool_action(&codex, "apply_patch")),
            [
                pair("fn one() {\n    a();\n\n}", "fn one() {\n    b();\n\n}"),
                pair("c();\né", "é();\né"),
            ]
        );
        let new_file =
            "*** Begin Patch\n*** Add File: a.rs\n+a();\n*** Update File: b.rs\n@@\n-c\n";
        assert_eq!(replaced_by_patch(new_file), []);
    }

    #[test]
    fn pre_edit_memory_lines_carry_their_record_id() {
        let row = json!({"table": "decisions", "id": ID_A, "line": "pool size is 32"});
        assert_eq!(
            file_memory_line(&row).as_deref(),
            Some(format!("  • [decisions] pool size is 32 (id={ID_A})").as_str())
        );
        // The file's own index summary is a record too.
        let index = json!({"match": "file_index", "id": ID_B, "file": "src/ledger.rs",
            "summary": "Ledger rounding."});
        assert_eq!(
            file_memory_line(&index).as_deref(),
            Some(format!("  • [file_index] Ledger rounding. (id={ID_B})").as_str())
        );
    }

    #[test]
    fn concurrent_hooks_lose_no_injected_id_across_the_trim() {
        const THREADS: usize = 8;
        const CALLS: usize = 20;
        const CHUNK: usize = 7;
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for t in 0..THREADS {
                let (project, session) = (project.path(), session.path());
                scope.spawn(move || {
                    let ctx = edit_ctx(project, session);
                    for c in 0..CALLS {
                        let ids: Vec<String> = (0..CHUNK)
                            .map(|i| format!("01M42C1J287BWJQYJD{t:02}{c:03}{i:03}"))
                            .collect();
                        ctx.note_injected(&ids);
                    }
                });
            }
        });
        // Each call appends CHUNK ids and trims past the cap as one step, so
        // the surviving count is what a single writer would leave.
        let mut expected = 0;
        for _ in 0..THREADS * CALLS {
            expected += CHUNK;
            if expected > INJECTED_IDS_MAX {
                expected = INJECTED_IDS_MAX / 2;
            }
        }
        let ctx = edit_ctx(project.path(), session.path());
        let raw = std::fs::read_to_string(ctx.sfile("injected")).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert!(
            THREADS * CALLS * CHUNK > INJECTED_IDS_MAX,
            "the test crosses the cap"
        );
        assert_eq!(
            lines.len(),
            expected,
            "an id appended during a trim was lost"
        );
        assert_eq!(
            ctx.injected_ids().len(),
            lines.len(),
            "no id is written twice"
        );
    }

    #[test]
    fn forgetting_injections_reopens_files_and_searches() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let ctx = edit_ctx(project.path(), session.path());
        ctx.note_injected(&[ID_A.to_string()]);
        for sentinel in ["recalled-abc", "searched-def", "booted", "manifest"] {
            std::fs::write(ctx.sfile(sentinel), "").unwrap();
        }
        ctx.forget_injections();
        assert!(ctx.injected_ids().is_empty());
        assert!(!ctx.sfile("recalled-abc").exists());
        assert!(!ctx.sfile("searched-def").exists());
        // Session state that is not about injections stays.
        assert!(ctx.sfile("booted").exists() && ctx.sfile("manifest").exists());
    }

    #[test]
    fn injected_ids_stay_bounded_and_a_session_start_forgets_them() {
        let project = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let ctx = edit_ctx(project.path(), session.path());
        let ids: Vec<String> = (0..INJECTED_IDS_MAX + 10)
            .map(|i| format!("01M42C1J287BWJQYJDZH{i:06}"))
            .collect();
        for chunk in ids.chunks(7) {
            ctx.note_injected(chunk);
        }
        let kept = ctx.injected_ids();
        assert!(kept.len() <= INJECTED_IDS_MAX, "{} ids kept", kept.len());
        assert!(kept.contains(ids.last().unwrap()), "the newest id is kept");
        assert!(!kept.contains(&ids[0]), "the oldest id is forgotten");

        ctx.forget_injections();
        assert!(ctx.injected_ids().is_empty());
    }

    #[test]
    fn record_id_shape() {
        assert!(is_record_id(ID_A));
        for not_id in [
            "2026-10-04T02:31:45Z",
            "0.9990000128746033",
            "decisions",
            "01M42C1J287BWJQYJDZH24733",
        ] {
            assert!(!is_record_id(not_id), "{not_id}");
        }
    }

    #[test]
    fn empty_axil_output_sniffer() {
        for out in ["", "  ", "[]", " [] ", "(no results)", "(no matches) for q"] {
            assert!(is_empty_axil_output(out), "{out:?} should read as empty");
        }
        assert!(is_empty_axil_output("(no code proxies matched 'q')"));
        assert!(!is_empty_axil_output("[{\"id\":\"x\"}]"));
        assert!(!is_empty_axil_output("hit: src/main.rs:42"));
    }

    /// What the stubbed `axil since 1h` lookup does.
    #[cfg(unix)]
    enum Since {
        Prints(&'static str),
        Fails,
        Hangs,
    }

    /// A brain whose own binary is a stub script, so the narrative lookup
    /// can find a store, find none, or fail the way a busy database does.
    /// Every call the stub gets is appended to `<dir>/calls`.
    #[cfg(unix)]
    fn stub_brain(dir: &Path, since: Since) -> HookCtx {
        use std::os::unix::fs::PermissionsExt;
        let calls = dir.join("calls");
        let tail = match since {
            Since::Prints(out) => format!("cat <<'EOF'\n{out}\nEOF\n"),
            Since::Fails => "exit 1\n".to_string(),
            Since::Hangs => "exec sleep 30\n".to_string(),
        };
        let exe = dir.join("axil-stub");
        // Written beside it and renamed over it: a drainer an earlier brain
        // in `dir` started runs in the background, so it can be executing
        // the old stub now, and a file being executed can't be opened for
        // writing (ETXTBSY).
        let written = dir.join("axil-stub.new");
        std::fs::write(
            &written,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\necho \"${HOOK_DEADLINE_ENV}\" > '{}'\n{tail}",
                calls.display(),
                dir.join("deadline").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&written, &exe).unwrap();
        HookCtx {
            dialect: Dialect::Claude,
            event: HookEvent {
                kind: EventKind::PostTool,
                session_id: "s1".into(),
                cwd: None,
                prompt: None,
                stop_hook_active: false,
                tool: None,
            },
            until: Instant::now() + Duration::from_secs(60),
            sid: "s1".into(),
            project_dir: dir.to_path_buf(),
            exe,
            // Never opened: the stub answers for it.
            db: Some(dir.join("memory.axil")),
            tmp: dir.to_path_buf(),
            files: SessionFiles {
                tmp: dir.to_path_buf(),
                sid: "s1".into(),
            },
            table_index_left: std::sync::OnceLock::new(),
        }
    }

    #[cfg(unix)]
    fn stub_calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// Each hook's budget leaves a margin inside the shortest timeout the
    /// Claude install gives its event, over every matcher.
    #[test]
    fn every_hook_budget_fits_inside_its_installed_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        crate::install_hooks_to_settings(&path).unwrap();
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let kinds = [
            EventKind::UserPrompt,
            EventKind::SessionStart,
            EventKind::PreTool,
            EventKind::PostTool,
            EventKind::Stop,
            EventKind::SessionEnd,
        ];
        for kind in kinds {
            let name = claude_event_name(kind);
            let shortest = settings["hooks"][name]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|group| group["hooks"].as_array().unwrap())
                .filter_map(|hook| hook["timeout"].as_u64())
                .min()
                .unwrap();
            let margin = Duration::from_millis(500);
            assert!(
                hook_budget(kind) + margin <= Duration::from_secs(shortest),
                "{name}: {shortest}s"
            );
        }
    }

    /// A lookup's child still running when the hook's budget runs out is
    /// killed, and the hook goes on without its output. The child is told
    /// when the hook must be done; past it no lookup starts.
    #[cfg(unix)]
    #[test]
    fn a_lookup_child_is_killed_when_the_hooks_budget_runs_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut brain = stub_brain(dir.path(), Since::Hangs);
        let started = Instant::now();
        // Long enough for the stub to start under a loaded machine.
        brain.until = started + Duration::from_secs(2);
        let until_ms = epoch_ms() + 2000;
        assert_eq!(brain.count_recent_narrative(), None);
        let took = started.elapsed();
        assert!(took >= Duration::from_secs(2), "{took:?}");
        assert!(took < Duration::from_secs(10), "{took:?}");
        let told: u64 = std::fs::read_to_string(dir.path().join("deadline"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(told.abs_diff(until_ms) < 200, "{told} vs {until_ms}");
        assert_eq!(brain.count_recent_narrative(), None);
        assert_eq!(stub_calls(dir.path()).len(), 1);
    }

    /// [`axil_core::Storage::table_index_state`], waiting out a busy file
    /// (see [`crate::retry_while_contended`]).
    #[cfg(unix)]
    fn state_of(path: &Path) -> TableIndexState {
        crate::retry_while_contended(|| axil_core::Storage::table_index_state(path)).unwrap()
    }

    /// A database at `path` with one record, its table index in the legacy
    /// layout a build from before the keyed index writes.
    #[cfg(unix)]
    fn legacy_database(path: &Path) {
        let db = axil_core::Axil::open(path).build().unwrap();
        db.insert("notes", json!({ "summary": "kept" })).unwrap();
        drop(db);
        crate::retry_while_contended(|| axil_core::Storage::open(path))
            .unwrap()
            .downgrade_table_index()
            .unwrap();
        assert_eq!(state_of(path), TableIndexState::Legacy);
    }

    /// The same, as an older build's writer leaves it when it is killed
    /// after a commit: not closed cleanly.
    #[cfg(unix)]
    fn unclean_legacy_database(path: &Path) {
        let source = path.with_extension("source");
        legacy_database(&source);
        let held = crate::retry_while_contended(|| {
            redb::Database::create(&source).map_err(axil_core::AxilError::from)
        })
        .unwrap();
        let txn = held.begin_write().unwrap();
        txn.open_table(redb::TableDefinition::<&str, &str>::new("older_writer"))
            .unwrap()
            .insert("wrote", "this")
            .unwrap();
        txn.commit().unwrap();
        std::fs::copy(&source, path).unwrap();
        drop(held);
        assert_eq!(state_of(path), TableIndexState::Unclean);
    }

    /// The calls the stub brain has had, once one has come.
    #[cfg(unix)]
    fn stub_calls_after_one(dir: &Path) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while stub_calls(dir).is_empty() {
            assert!(Instant::now() < deadline, "nothing called the stub");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Room for a second call to show up, were one made.
        std::thread::sleep(Duration::from_millis(300));
        stub_calls(dir)
    }

    /// A lookup that finds the table index in the legacy layout, or the
    /// file not closed cleanly, runs no child, whose writable open would
    /// convert or repair it under the hook's budget: the hook starts a
    /// drainer instead, once, goes on without the lookup's output, and notes
    /// that in the session's problems.
    #[cfg(unix)]
    #[test]
    fn a_lookup_leaves_a_legacy_or_unclean_file_to_a_drainer() {
        for unclean in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("memory.axil");
            if unclean {
                unclean_legacy_database(&db);
            } else {
                legacy_database(&db);
            }
            let brain = stub_brain(dir.path(), Since::Prints("2"));
            assert_eq!(brain.axil_db_out(&["since", "1h"]), None);
            assert_eq!(brain.axil_db_out(&["since", "1h"]), None);
            assert_eq!(
                stub_calls_after_one(dir.path()),
                [format!("--db {} hook drain", db.display())],
                "unclean: {unclean}"
            );
            let problems = std::fs::read_to_string(brain.sfile("problems")).unwrap();
            assert_eq!(problems.matches("lookups_skipped").count(), 1, "{problems}");
            assert_ne!(state_of(&db), TableIndexState::Keyed);
        }
    }

    /// A session start, with time to spare, waits for the drainer and then
    /// looks up as usual.
    #[cfg(unix)]
    #[test]
    fn a_session_start_waits_for_the_drainer_and_then_looks_up() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.axil");
        legacy_database(&db);
        let mut brain = stub_brain(dir.path(), Since::Prints("2"));
        brain.event.kind = EventKind::SessionStart;
        // The stub drainer converts nothing: this thread does, a moment on,
        // while the hook asks.
        let converting = {
            let db = db.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                loop {
                    match axil_core::Storage::open(&db) {
                        Err(e) if e.is_busy() => std::thread::sleep(Duration::from_millis(5)),
                        other => break drop(other.unwrap()),
                    }
                }
            })
        };
        assert_eq!(
            brain
                .axil_db_out(&["since", "1h"])
                .as_deref()
                .map(str::trim),
            Some("2")
        );
        converting.join().unwrap();
        let calls = stub_calls(dir.path());
        assert!(calls.iter().any(|c| c.ends_with("hook drain")), "{calls:?}");
        assert!(calls.iter().any(|c| c.ends_with("since 1h")), "{calls:?}");
        assert!(!brain.sfile("problems").exists());
    }

    /// A session's first tool call whose lookups were left out boots
    /// nothing, so it leaves the boot to the next tool call.
    #[cfg(unix)]
    #[test]
    fn a_first_tool_call_without_lookups_leaves_the_boot_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.axil");
        legacy_database(&db);
        let mut brain = stub_brain(dir.path(), Since::Prints("2"));
        brain.event.kind = EventKind::PreTool;
        brain.on_pre_tool().unwrap();
        assert!(brain.lookups_left_out());
        assert!(!brain.sfile("booted").exists());

        // The stub drainer converts nothing: this does.
        drop(crate::retry_while_contended(|| axil_core::Storage::open(&db)).unwrap());
        let mut brain = stub_brain(dir.path(), Since::Prints("2"));
        brain.event.kind = EventKind::PreTool;
        brain.on_pre_tool().unwrap();
        assert!(!brain.lookups_left_out());
        assert!(brain.sfile("booted").exists());
    }

    /// A drainer converts a legacy table index, and repairs a file not
    /// closed cleanly, before it looks at its queue, and the next hook's
    /// lookups run.
    #[cfg(unix)]
    #[test]
    fn a_drainer_converts_a_legacy_or_unclean_file() {
        for unclean in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("memory.axil");
            if unclean {
                unclean_legacy_database(&db);
            } else {
                legacy_database(&db);
            }
            drain(&db).unwrap();
            assert_eq!(state_of(&db), TableIndexState::Keyed);
            let log = std::fs::read_to_string(queue_dir(&db).join("drain.log")).unwrap();
            let done = if unclean {
                "repaired the database"
            } else {
                "converted the table index"
            };
            assert!(log.contains(done), "{log}");
            let handle =
                crate::retry_while_contended(|| axil_core::Axil::open(&db).build()).unwrap();
            assert_eq!(handle.list("notes").unwrap().len(), 1);
            drop(handle);

            let brain = stub_brain(dir.path(), Since::Prints("2"));
            assert_eq!(
                brain
                    .axil_db_out(&["since", "1h"])
                    .as_deref()
                    .map(str::trim),
                Some("2")
            );
        }
    }

    /// A drainer that finds the database held says nothing: the holder
    /// converts it if it needs converting.
    #[cfg(unix)]
    #[test]
    fn a_drainer_logs_nothing_when_another_process_holds_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.axil");
        legacy_database(&db);
        let held = redb::Database::create(&db).unwrap();
        convert_table_index_waiting(&db, &queue_dir(&db), Duration::from_millis(50));
        drop(held);
        assert!(!queue_dir(&db).join("drain.log").exists());
    }

    /// Drainers started at once may each find the file legacy, but what
    /// the log says comes from each one's own open: one conversion.
    #[cfg(unix)]
    #[test]
    fn drainers_started_at_once_log_one_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.axil");
        legacy_database(&db);
        let queue = queue_dir(&db);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| convert_table_index_waiting(&db, &queue, Duration::from_secs(10)));
            }
        });
        assert_eq!(state_of(&db), TableIndexState::Keyed);
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert_eq!(log.matches("converted the table index").count(), 1, "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn task_reminder_only_when_nothing_was_stored() {
        // Nothing stored in the last hour: remind, once per task.
        let dir = tempfile::tempdir().unwrap();
        let brain = stub_brain(dir.path(), Since::Prints(r#"[{"table": "_sessions"}]"#));
        assert_eq!(brain.task_store_reminder("7"), Some(STORE_REMINDER));
        assert_eq!(brain.task_store_reminder("7"), None);
        assert_eq!(stub_calls(dir.path()).len(), 1, "a claimed task never looks again");
        assert!(stub_calls(dir.path())[0].ends_with("since 1h"));

        // A decision stored: silent, and the task is still claimed.
        let dir = tempfile::tempdir().unwrap();
        let brain = stub_brain(dir.path(), Since::Prints(r#"[{"table": "decisions"}]"#));
        assert_eq!(brain.task_store_reminder("7"), None);
        let brain = stub_brain(dir.path(), Since::Prints("[]"));
        assert_eq!(brain.task_store_reminder("7"), None, "an old completion must not fire");

        // A busy database is not "nothing stored": silent.
        let dir = tempfile::tempdir().unwrap();
        let brain = stub_brain(dir.path(), Since::Fails);
        assert_eq!(brain.task_store_reminder("7"), None);
    }

    #[cfg(unix)]
    #[test]
    fn todo_reminder_only_when_nothing_was_stored() {
        let dir = tempfile::tempdir().unwrap();
        let brain = stub_brain(dir.path(), Since::Prints("[]"));
        assert_eq!(brain.todo_store_reminder(1), Some(STORE_REMINDER));
        // No new completion: no lookup at all, and no reminder.
        assert_eq!(brain.todo_store_reminder(1), None);
        assert_eq!(brain.todo_store_reminder(0), None);
        assert_eq!(stub_calls(dir.path()).len(), 1);

        // A store present: silent, but the count still moves on.
        let dir = tempfile::tempdir().unwrap();
        let brain = stub_brain(dir.path(), Since::Prints(r#"[{"table": "errors"}]"#));
        assert_eq!(brain.todo_store_reminder(2), None);
        let brain = stub_brain(dir.path(), Since::Prints("[]"));
        assert_eq!(brain.todo_store_reminder(2), None, "an old completion must not fire");
        assert_eq!(brain.todo_store_reminder(3), Some(STORE_REMINDER));

        // Busy database: silent.
        let dir = tempfile::tempdir().unwrap();
        let brain = stub_brain(dir.path(), Since::Fails);
        assert_eq!(brain.todo_store_reminder(1), None);

        // No database at all: no lookup, no reminder.
        let dir = tempfile::tempdir().unwrap();
        let mut brain = stub_brain(dir.path(), Since::Prints("[]"));
        brain.db = None;
        assert_eq!(brain.todo_store_reminder(1), None);
        assert!(stub_calls(dir.path()).is_empty());
    }

    #[test]
    fn pre_edit_bullets_prefer_the_context_line() {
        let row = json!({"table": "errors", "summary": "hook counters reset",
            "line": "hook counters reset → keep them per session (state lived per turn)"});
        assert_eq!(
            file_memory_line(&row).as_deref(),
            Some("  • [errors] hook counters reset → keep them per session (state lived per turn)")
        );
        // A row without a line keeps its summary, cut to the same bound.
        let index = json!({"match": "file_index", "summary": "x".repeat(900)});
        let bullet = file_memory_line(&index).unwrap();
        assert!(bullet.starts_with("  • [file_index] xxx"), "{bullet}");
        assert!(bullet.len() <= crate::CONTEXT_LINE_MAX_BYTES + 20, "{}", bullet.len());
        // A multi-line summary stays on its bullet's line.
        let multi = json!({"match": "file_index", "summary": "line one\n\n  line two\t"});
        assert_eq!(
            file_memory_line(&multi).as_deref(),
            Some("  • [file_index] line one line two")
        );
        // Nothing to show: no blank bullet.
        assert_eq!(file_memory_line(&json!({"match": "related_files", "related": []})), None);
        assert_eq!(file_memory_line(&json!({"table": "context", "line": null, "summary": " "})), None);
    }

    #[test]
    fn axil_subcommand_extraction() {
        assert_eq!(extract_axil_subcmd("axil recall \"q\" --top-k 5"), "recall");
        assert_eq!(
            extract_axil_subcmd("./target/release/axil code-search q"),
            "code-search"
        );
        // Global options and their values are skipped.
        assert_eq!(
            extract_axil_subcmd("axil --db x.axil store errors '{}'"),
            "store"
        );
        assert_eq!(extract_axil_subcmd("cargo build"), "");
        assert_eq!(
            axil_subcommands("axil store decisions '{}' && axil recall \"x\""),
            vec!["store".to_string(), "recall".to_string()]
        );
        // A heredoc body is data, not commands.
        assert!(axil_subcommands("cat <<'EOF'\naxil store x\nEOF").is_empty());
    }

    #[test]
    fn exit_code_tolerates_string_number_and_roots() {
        assert_eq!(
            response_exit_code(&json!({"tool_response": {"exitCode": 1}})),
            1
        );
        assert_eq!(
            response_exit_code(&json!({"tool_response": {"exit_code": "2"}})),
            2
        );
        assert_eq!(
            response_exit_code(&json!({"toolResult": {"exitCode": 3}})),
            3
        );
        assert_eq!(response_exit_code(&json!({"tool_response": {}})), 0);
        assert_eq!(response_exit_code(&json!({})), 0);
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        let s = "aé漢字x";
        for max in 0..=s.len() {
            let t = truncate_utf8(s, max);
            assert!(t.len() <= max);
            assert!(s.starts_with(t));
        }
    }

    #[test]
    fn sanitized_session_ids_are_path_safe() {
        assert_eq!(sanitize_id("abc-123_D.4"), "abc-123_D.4");
        assert_eq!(sanitize_id("../../etc/passwd"), "..-..-etc-passwd");
        assert_eq!(sanitize_id("a b/c"), "a-b-c");
    }

    #[test]
    fn fnv_hash_is_stable() {
        assert_eq!(fnv1a("src/main.rs"), fnv1a("src/main.rs"));
        assert_ne!(fnv1a("a"), fnv1a("b"));
    }

    #[test]
    fn first_quoted_arg_prefers_double_quotes() {
        assert_eq!(
            first_quoted_arg(r#"rg "hello world" 'src'"#),
            Some("hello world".into())
        );
        assert_eq!(first_quoted_arg("rg 'single'"), Some("single".into()));
        assert_eq!(first_quoted_arg("rg plain"), None);
    }

    // ── Dialect parsing ───────────────────────────────────────────────

    #[test]
    fn claude_events_map_to_canonical_kinds() {
        let ev = parse_claude(
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "s1",
                "cwd": "/repo",
                "tool_name": "Edit",
                "tool_input": {"file_path": "/repo/src/a.rs", "new_string": "x"}
            }),
            None,
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::PreTool);
        assert_eq!(
            ev.tool,
            Some(ToolAction::FileEdit {
                path: "/repo/src/a.rs".into(),
                snippet: Some("x".into()),
                replaced: Vec::new(),
            })
        );

        let ev = parse_claude(
            &json!({"hook_event_name": "Stop", "session_id": "s1", "stop_hook_active": true}),
            None,
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::Stop);
        assert!(ev.stop_hook_active);
    }

    #[test]
    fn claude_todowrite_counts_completed() {
        let ev = parse_claude(
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s1",
                "tool_name": "TodoWrite",
                "tool_input": {"todos": [
                    {"content": "a", "status": "completed"},
                    {"content": "b", "status": "pending"},
                    {"content": "c", "status": "completed"}
                ]}
            }),
            None,
        )
        .unwrap();
        assert_eq!(ev.tool, Some(ToolAction::Todo { completed_count: 2 }));
    }

    #[test]
    fn codex_shell_accepts_argv_arrays_and_apply_patch() {
        // Codex's shell tool is literally "Bash"; tool_input is schema-any,
        // so both string and argv-array commands must parse.
        let ev = parse_codex(
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "s1",
                "tool_name": "Bash",
                "tool_input": {"command": ["rg", "adaptive_ef", "src/"]}
            }),
            None,
        )
        .unwrap();
        match ev.tool {
            Some(ToolAction::Shell { ref command, .. }) => {
                assert_eq!(command, "rg adaptive_ef src/")
            }
            other => panic!("expected Shell, got {other:?}"),
        }

        let patch = "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-a\n+b\n*** End Patch";
        let ev = parse_codex(
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s1",
                "tool_name": "apply_patch",
                "tool_input": {"input": patch}
            }),
            None,
        )
        .unwrap();
        match ev.tool {
            Some(ToolAction::FileEdit { ref path, .. }) => assert_eq!(path, "src/lib.rs"),
            other => panic!("expected FileEdit, got {other:?}"),
        }
    }

    #[test]
    fn copilot_pascalcase_snake_payloads_parse_like_claude() {
        // Axil registers PascalCase events → snake_case fields plus
        // hook_event_name, with Copilot's lowercase runtime tool names.
        let ev = parse_copilot(
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "s1",
                "cwd": "/repo",
                "tool_name": "bash",
                "tool_input": {"command": "ls -la"}
            }),
            None,
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::PreTool);
        match ev.tool {
            Some(ToolAction::Shell { ref command, .. }) => assert_eq!(command, "ls -la"),
            other => panic!("expected Shell, got {other:?}"),
        }

        let ev = parse_copilot(
            &json!({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": "/repo"}),
            None,
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::SessionStart);

        // agentStop's PascalCase alias is Stop.
        let ev = parse_copilot(&json!({"hook_event_name": "Stop", "session_id": "s1"}), None)
            .unwrap();
        assert_eq!(ev.kind, EventKind::Stop);
    }

    #[test]
    fn copilot_camelcase_and_string_encoded_args_tolerated() {
        // Hand-written camelCase configs: no event name in the payload
        // (needs --event) and toolArgs may be a JSON-encoded STRING —
        // the documented gotcha from the official test payload.
        let ev = parse_copilot(
            &json!({
                "sessionId": "s1",
                "cwd": "/tmp",
                "toolName": "bash",
                "toolArgs": "{\"command\":\"ls\"}"
            }),
            Some("preToolUse"),
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::PreTool);
        match ev.tool {
            Some(ToolAction::Shell { ref command, .. }) => assert_eq!(command, "ls"),
            other => panic!("expected Shell, got {other:?}"),
        }

        // edit tool with object args.
        let ev = parse_copilot(
            &json!({
                "eventName": "postToolUse",
                "sessionId": "s1",
                "toolName": "edit",
                "toolArgs": {"path": "src/a.rs", "new_str": "x"}
            }),
            None,
        )
        .unwrap();
        match ev.tool {
            Some(ToolAction::FileEdit { ref path, .. }) => assert_eq!(path, "src/a.rs"),
            other => panic!("expected FileEdit, got {other:?}"),
        }
    }

    #[test]
    fn droid_execute_maps_to_shell() {
        let ev = parse_droid(
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s1",
                "tool_name": "Execute",
                "tool_input": {"command": "cargo test"},
                "tool_response": {"exitCode": 1, "stdout": "boom"}
            }),
            None,
        )
        .unwrap();
        match ev.tool {
            Some(ToolAction::Shell {
                ref command,
                exit_code,
                ..
            }) => {
                assert_eq!(command, "cargo test");
                assert_eq!(exit_code, 1);
            }
            other => panic!("expected Shell, got {other:?}"),
        }
    }

    #[test]
    fn patch_path_extraction() {
        assert_eq!(
            first_patch_path("*** Begin Patch\n*** Add File: a/b.txt\n+hi"),
            Some("a/b.txt".into())
        );
        assert_eq!(first_patch_path("no markers here"), None);
    }

    #[test]
    fn qwen_snake_case_payloads_and_tools_parse() {
        // Qwen kept the Claude-style event spellings + snake_case fields.
        let ev = parse_gemini(
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "q1",
                "cwd": "/repo",
                "tool_name": "run_shell_command",
                "tool_input": {"command": "rg adaptive_ef src/"}
            }),
            None,
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::PreTool);
        match ev.tool {
            Some(ToolAction::Shell { ref command, .. }) => {
                assert_eq!(command, "rg adaptive_ef src/")
            }
            other => panic!("expected Shell, got {other:?}"),
        }

        // Legacy Gemini CLI aliases still map.
        let ev = parse_gemini(
            &json!({
                "hook_event_name": "AfterTool",
                "session_id": "q1",
                "tool_name": "write_file",
                "tool_input": {"file_path": "src/a.rs", "content": "x"}
            }),
            None,
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::PostTool);
        match ev.tool {
            Some(ToolAction::FileEdit { ref path, .. }) => assert_eq!(path, "src/a.rs"),
            other => panic!("expected FileEdit, got {other:?}"),
        }

        // Qwen's todo tool.
        let ev = parse_gemini(
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "q1",
                "tool_name": "todo_write",
                "tool_input": {"todos": [
                    {"content": "a", "status": "completed"},
                    {"content": "b", "status": "pending"}
                ]}
            }),
            None,
        )
        .unwrap();
        assert_eq!(ev.tool, Some(ToolAction::Todo { completed_count: 1 }));

        // Stop carries stop_hook_active.
        let ev = parse_gemini(
            &json!({"hook_event_name": "Stop", "session_id": "q1", "stop_hook_active": true}),
            None,
        )
        .unwrap();
        assert!(ev.stop_hook_active);
    }

    #[test]
    fn antigravity_events_need_override_and_use_conversation_id() {
        // No event name in the payload → --event is mandatory.
        let payload = json!({
            "toolCall": {"name": "run_command",
                "args": {"CommandLine": "npm test", "Cwd": "/workspace/p"}},
            "stepIdx": 19,
            "conversationId": "ec33ebf9",
            "workspacePaths": ["/workspace/p"]
        });
        assert!(parse_antigravity(&payload, None).is_none());

        let ev = parse_antigravity(&payload, Some("PreToolUse")).unwrap();
        assert_eq!(ev.kind, EventKind::PreTool);
        assert_eq!(ev.session_id, "ec33ebf9");
        assert_eq!(ev.cwd.as_deref(), Some("/workspace/p"));
        match ev.tool {
            Some(ToolAction::Shell { ref command, .. }) => assert_eq!(command, "npm test"),
            other => panic!("expected Shell, got {other:?}"),
        }

        // PreInvocation maps to the PreModel channel.
        let ev = parse_antigravity(
            &json!({"conversationId": "c1", "workspacePaths": ["/w"], "invocationNum": 1}),
            Some("PreInvocation"),
        )
        .unwrap();
        assert_eq!(ev.kind, EventKind::PreModel);

        // PostToolUse carries only an optional error — surfaced as a
        // failed shell action so error capture runs.
        let ev = parse_antigravity(
            &json!({"conversationId": "c1", "workspacePaths": ["/w"], "stepIdx": 3,
                    "error": "command exited 1"}),
            Some("PostToolUse"),
        )
        .unwrap();
        match ev.tool {
            Some(ToolAction::Shell { exit_code, ref stdout, .. }) => {
                assert_eq!(exit_code, 1);
                assert_eq!(stdout, "command exited 1");
            }
            other => panic!("expected Shell failure, got {other:?}"),
        }
    }

    #[test]
    fn unknown_events_are_ignored() {
        assert!(parse_claude(
            &json!({"hook_event_name": "PreCompact", "session_id": "s1"}),
            None
        )
        .is_none());
        assert!(parse_copilot(&json!({"eventName": "notification", "sessionId": "s1"}), None).is_none());
    }

    /// Golden-fixture regression gate for the dialect field mappings.
    ///
    /// Each `tests/fixtures/hooks/<dialect>.json` holds representative hook
    /// payloads and the canonical parse they must produce. The `expect`
    /// shape is exactly what `axil hook capture` writes in its `parsed`
    /// block (same [`tool_summary`]), so a real captured payload can be
    /// dropped straight into a fixture as `{payload, expect}` to lock it.
    /// A tool contract that drifts (or a mapping that regresses) fails here.
    #[test]
    fn dialect_fixtures_parse_as_expected() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("hooks");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("read fixtures dir {}: {e}", dir.display()))
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no hook fixtures found in {}", dir.display());

        let mut cases_run = 0usize;
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap();
            let doc: Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", path.display()));
            let dialect_str = doc["dialect"].as_str().expect("fixture missing `dialect`");
            let dialect =
                Dialect::parse(dialect_str).unwrap_or_else(|| panic!("unknown dialect '{dialect_str}' in {}", path.display()));

            for case in doc["cases"].as_array().expect("fixture missing `cases`") {
                let name = case["name"].as_str().unwrap_or("<unnamed>");
                let event_override = case["event"].as_str();
                let payload = &case["payload"];

                let ev = parse_event(dialect, payload, event_override);
                let actual = json!({
                    "event": ev.as_ref().map(|e| format!("{:?}", e.kind)),
                    "tool": ev.as_ref().and_then(|e| e.tool.as_ref()).map(tool_summary),
                });
                assert_eq!(
                    actual, case["expect"],
                    "\n{} :: {name}\n  payload: {payload}\n  expected: {}\n  actual:   {actual}",
                    path.display(),
                    case["expect"],
                );
                cases_run += 1;
            }
        }
        // Guard against an empty/renamed fixture set silently passing.
        assert!(cases_run >= 20, "expected >=20 fixture cases, ran {cases_run}");
    }

    fn age_file(path: &Path, secs: u64) {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    /// Serializes the drain lock tests. One of them spawns a process, and on
    /// Unix a child holds a copy of every handle open in this process until
    /// it execs, the OS lock of a handle another test just dropped included.
    fn drain_lock_serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `DrainLock::acquire` where this process has just released the OS lock.
    /// Any other test in this binary that spawns a process can hold a copy of
    /// the released handle for a moment (see `drain_lock_serial`), so a
    /// `None` is retried briefly; a lock that is never released still fails.
    fn acquire_after_release(dir: &Path) -> Option<DrainLock> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let lock = DrainLock::acquire(dir);
            if lock.is_some() || std::time::Instant::now() > deadline {
                return lock;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Not a test on its own: `drain_lock_freed_when_holder_is_killed` runs
    /// the test binary on just this function to get a second process that
    /// holds the lock until it is killed.
    #[test]
    #[ignore = "helper process for drain_lock_freed_when_holder_is_killed"]
    fn drain_lock_holder_process() {
        let Some(dir) = std::env::var_os("AXIL_TEST_DRAIN_LOCK_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let _lock = DrainLock::acquire(&dir).expect("helper takes the free lock");
        std::fs::write(dir.join("holder.ready"), "").unwrap();
        std::thread::sleep(Duration::from_secs(120));
    }

    #[cfg(unix)]
    #[test]
    fn drain_lock_freed_when_holder_is_killed() {
        let _serial = drain_lock_serial();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "hook_brain::tests::drain_lock_holder_process",
                "--exact",
                "--ignored",
                "--test-threads=1",
            ])
            .env("AXIL_TEST_DRAIN_LOCK_DIR", dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready = dir.join("holder.ready");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !ready.exists() {
            if std::time::Instant::now() > deadline || child.try_wait().unwrap().is_some() {
                let _ = child.kill();
                panic!("helper process never took the drain lock");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            DrainLock::acquire(dir).is_none(),
            "a live holder in another process keeps the lock"
        );

        child.kill().unwrap(); // SIGKILL: no Drop, the lock file stays behind
        child.wait().unwrap();
        let path = dir.join("drain.lock");
        assert!(path.exists(), "a killed holder leaves its lock file");
        let lock = DrainLock::acquire(dir).expect("a killed holder's lock is free at once");
        drop(lock);
        assert!(!path.exists(), "dropping the lock removes the file");
    }

    #[test]
    fn drain_lock_live_holder_with_old_mtime_is_not_stolen() {
        let _serial = drain_lock_serial();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let held = DrainLock::acquire(dir).expect("free lock");
        // Older than the mtime rule ever allowed: a long job, or a laptop
        // that slept through it.
        age_file(&dir.join("drain.lock"), DRAIN_LOCK_STALE_SECS * 4);
        assert!(DrainLock::acquire(dir).is_none());
        assert!(dir.join("drain.lock").exists());
        drop(held);
        assert!(acquire_after_release(dir).is_some());
    }

    #[test]
    fn drain_lock_honors_an_older_axil_until_stale() {
        let _serial = drain_lock_serial();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let path = dir.join("drain.lock");
        // What an older drainer writes: a bare pid, and no OS lock.
        std::fs::write(&path, "4242").unwrap();
        // This takes the OS lock, finds the live legacy holder and lets go.
        assert!(DrainLock::acquire(dir).is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "4242");

        age_file(&path, DRAIN_LOCK_STALE_SECS + 60);
        let lock = acquire_after_release(dir).expect("a stale legacy lock is taken over");
        assert!(lock_body(&lock).starts_with(DRAIN_LOCK_TAG));
        drop(lock);
    }

    /// The lock file's content, read through the holder's own handle: on
    /// Windows the OS lock is a mandatory byte-range lock, so a read through
    /// any other handle fails while it is held.
    fn lock_body(lock: &DrainLock) -> String {
        use std::io::{Read as _, Seek as _};
        let mut file = lock.file.as_ref().expect("held by an OS lock");
        file.seek(std::io::SeekFrom::Start(0)).unwrap();
        let mut body = String::new();
        file.read_to_string(&mut body).unwrap();
        body
    }

    /// Stands in for a filesystem that refuses OS locks.
    fn refuse_os_lock(_: &std::fs::File) -> Result<(), std::fs::TryLockError> {
        Err(std::fs::TryLockError::Error(std::io::Error::from(
            std::io::ErrorKind::Unsupported,
        )))
    }

    #[test]
    fn drain_lock_without_os_locks_falls_back_to_the_age_rule() {
        let _serial = drain_lock_serial();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let path = dir.join("drain.lock");
        let pid = std::process::id().to_string();

        let held = DrainLock::acquire_with(dir, refuse_os_lock)
            .expect("a free lock is taken without OS locks");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), pid);
        let log = std::fs::read_to_string(dir.join("drain.log")).unwrap();
        assert!(log.contains("OS file locks unavailable"), "{log}");
        assert!(
            DrainLock::acquire_with(dir, refuse_os_lock).is_none(),
            "the holder excludes the next drainer"
        );
        assert!(
            DrainLock::acquire(dir).is_none(),
            "and one on a filesystem where OS locks work"
        );
        drop(held);
        assert!(!path.exists(), "dropping the lock removes the file");

        // A drainer that died leaves its pid; the lock is taken over once stale.
        std::fs::write(&path, "4242").unwrap();
        assert!(DrainLock::acquire_with(dir, refuse_os_lock).is_none());
        age_file(&path, DRAIN_LOCK_STALE_SECS + 60);
        let lock = DrainLock::acquire_with(dir, refuse_os_lock)
            .expect("a stale lock is taken over without OS locks");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), pid);
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn drain_lock_os_lock_holder_is_not_judged_by_age_when_locking_fails() {
        let _serial = drain_lock_serial();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let path = dir.join("drain.lock");
        let held = DrainLock::acquire(dir).expect("free lock");
        // One job past the age rule, and then a lock call that errors (a
        // transient ENOLCK, say) instead of reporting the lock held.
        age_file(&path, DRAIN_LOCK_STALE_SECS * 4);
        assert!(
            DrainLock::acquire_with(dir, refuse_os_lock).is_none(),
            "a live OS-lock holder keeps the queue"
        );
        assert!(path.exists(), "and its lock file");
        // On Windows the holder's mandatory lock keeps the tag unreadable
        // and its open handle keeps the file from being removed instead.
        #[cfg(unix)]
        {
            let log = std::fs::read_to_string(dir.join("drain.log")).unwrap();
            assert!(log.contains("names an OS-lock holder"), "{log}");
        }
        drop(held);
        assert!(!path.exists());
        let lock = DrainLock::acquire_with(dir, refuse_os_lock)
            .expect("a free lock is still taken without OS locks");
        drop(lock);
    }

    /// A runner that records each step it is given, with what the queue
    /// directory held while it ran, and answers as a database would.
    struct Recorder {
        dir: PathBuf,
        steps: Vec<String>,
        /// The queue's file names while each step ran.
        seen: Vec<Vec<String>>,
        /// Steps whose first word fails.
        failing: Vec<&'static str>,
        /// Steps whose first word finds the database busy past the wait,
        /// and gives up.
        busy: Vec<&'static str>,
        /// Its drainer is stopping: a write of a job none of whose writes
        /// started does not start.
        stopping: bool,
    }

    impl Recorder {
        fn new(dir: &Path) -> Self {
            Self {
                dir: dir.to_path_buf(),
                steps: Vec::new(),
                seen: Vec::new(),
                failing: Vec::new(),
                busy: Vec::new(),
                stopping: false,
            }
        }

        fn look(&mut self) {
            let mut names: Vec<String> = std::fs::read_dir(&self.dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".job") || n.ends_with(".running"))
                .collect();
            names.sort();
            self.seen.push(names);
        }
    }

    impl JobRunner for Recorder {
        fn write(
            &mut self,
            args: &[String],
            stdin: Option<&str>,
            _env: Option<&[(String, String)]>,
            claim: &JobClaim,
        ) -> std::result::Result<String, String> {
            if !claim.start(!self.stopping) {
                return Err(WITHHELD.into());
            }
            self.look();
            let mut step = args.join(" ");
            if let Some(stdin) = stdin {
                step.push_str(&format!(" <{stdin}"));
            }
            self.steps.push(step);
            if self.busy.contains(&args[0].as_str()) {
                claim.give_up_busy();
                return Err(step_failed(args, "Error: database busy\n"));
            }
            if self.failing.contains(&args[0].as_str()) {
                return Err(step_failed(args, "{\"error\":\"on purpose\"}\n"));
            }
            Ok(match args[0].as_str() {
                "store" => r#"{"id":"01M4Z06PE0FK6QVKK92X7R6JPE","table":"_sessions"}"#.into(),
                _ => "{}".into(),
            })
        }

        fn read(&mut self, args: &[&str], stdin: &[u8]) -> Option<String> {
            self.look();
            self.steps.push(format!(
                "{} <{}",
                args.join(" "),
                String::from_utf8_lossy(stdin)
            ));
            Some(r#"[{"name":"validate_token","type":"code"}]"#.into())
        }
    }

    fn close_session(problems: Option<&str>) -> Job {
        close_session_of(vec!["src/auth.rs".into()], problems)
    }

    /// A claim on a fresh job file in `queue`, for a job run directly.
    fn fresh_claim(queue: &Path) -> JobClaim {
        let job = queue.join("0-fresh.job");
        std::fs::write(&job, b"{}").unwrap();
        JobClaim::new(&job)
    }

    fn close_session_of(files: Vec<String>, problems: Option<&str>) -> Job {
        Job::CloseSession {
            session: "s1".into(),
            project_dir: PathBuf::from("/p"),
            files,
            content: "fn validate_token() {}".into(),
            problems: problems.map(str::to_string),
            ended_at: "2026-10-15T00:00:00Z".into(),
            last_edit_at: Some("2026-10-14T23:00:00Z".into()),
        }
    }

    /// A session's close runs its steps in this order, each once: the
    /// entities of what the session wrote, the `_sessions` row, its links,
    /// the worker, beliefs, and session-heal with the session's problems.
    #[test]
    fn a_session_close_runs_its_steps_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let queue = queue_dir(&db);
        std::fs::create_dir_all(&queue).unwrap();
        let exe = Path::new("/nonexistent/axil");
        let mut runner = Recorder::new(&queue);
        run_job(
            &mut runner,
            &fresh_claim(&queue),
            exe,
            &db,
            &close_session(Some("{\"kind\":\"x\"}\n")),
            &mut JobMeta::default(),
        )
        .unwrap();
        let problems = queue.join("s1.problems");
        // A build without `auto-link` has no such step.
        let linked = cfg!(all(feature = "embed", feature = "graph"));
        let mut steps = vec![
            "extract-entities - <fn validate_token() {}".to_string(),
            format!(
                "store _sessions {}",
                json!({
                    "session": "s1",
                    "files_changed": ["src/auth.rs"],
                    "file_count": 1,
                    "entities": [{"name": "validate_token", "type": "code"}],
                    "entity_count": 1,
                    "ended_at": "2026-10-15T00:00:00Z",
                    "last_edit_at": "2026-10-14T23:00:00Z",
                })
            ),
            "auto-link 01M4Z06PE0FK6QVKK92X7R6JPE".to_string(),
            "worker run".to_string(),
            "beliefs --generate".to_string(),
            format!(
                "session-heal --session s1 --problems-file {}",
                problems.display()
            ),
        ];
        if !linked {
            steps.remove(2);
        }
        assert_eq!(runner.steps, steps);
        assert!(!problems.exists(), "the problems file is removed after");

        // A session that wrote nothing is only healed.
        let mut runner = Recorder::new(&queue);
        let quiet = close_session_of(Vec::new(), None);
        let meta = &mut JobMeta::default();
        run_job(&mut runner, &fresh_claim(&queue), exe, &db, &quiet, meta).unwrap();
        assert_eq!(runner.steps, ["session-heal --session s1"]);

        // Without the `_sessions` row the job fails there; a step after it
        // that fails does not stop the ones that follow.
        let mut runner = Recorder::new(&queue);
        runner.failing = vec!["store"];
        let claim = fresh_claim(&queue);
        let meta = &mut JobMeta::default();
        let err = run_job(&mut runner, &claim, exe, &db, &close_session(None), meta).unwrap_err();
        assert_eq!(err, r#"`axil store` failed: {"error":"on purpose"}"#);
        assert_eq!(runner.steps.len(), 2, "{:?}", runner.steps);
        let mut runner = Recorder::new(&queue);
        runner.failing = vec!["auto-link", "worker"];
        let claim = fresh_claim(&queue);
        let meta = &mut JobMeta::default();
        run_job(&mut runner, &claim, exe, &db, &close_session(None), meta).unwrap();
        assert_eq!(
            runner.steps.len(),
            5 + usize::from(linked),
            "{:?}",
            runner.steps
        );
    }

    /// The queue protocol: jobs run in the order their names sort, each
    /// renamed from `.job` to `.running` while it runs and removed after,
    /// a failed one logged and removed too, never run again.
    #[test]
    fn a_job_is_claimed_as_running_and_removed_once_run() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let exe = Path::new("/nonexistent/axil");
        let queue = queue_dir(&db);
        std::fs::create_dir_all(&queue).unwrap();
        for (name, job) in [
            ("2-a", Job::axil(&["store", "decisions", "{}"], None)),
            (
                "1-b",
                Job::axil(&["store", "context", "-"], Some("{\"n\":1}")),
            ),
            ("3-c", Job::axil(&["auto-capture", "-"], Some("text"))),
        ] {
            std::fs::write(
                queue.join(format!("{name}.job")),
                serde_json::to_vec(&job).unwrap(),
            )
            .unwrap();
        }
        let mut runner = Recorder::new(&queue);
        runner.failing = vec!["auto-capture"];
        let mut ran = Vec::new();
        while let Some(job) = next_job(&queue) {
            ran.push(run_job_file(
                &mut runner,
                exe,
                &db,
                &queue,
                &JobClaim::new(&job),
            ));
        }
        assert_eq!(ran, [Some(true), Some(true), Some(false)]);
        assert_eq!(
            runner.steps,
            [
                "store context - <{\"n\":1}",
                "store decisions {}",
                "auto-capture - <text"
            ]
        );
        assert_eq!(
            runner.seen,
            [
                vec!["1-b.running", "2-a.job", "3-c.job"],
                vec!["2-a.running", "3-c.job"],
                vec!["3-c.running"],
            ]
        );
        assert!(queue_files(&queue, "job").is_empty());
        assert!(queue_files(&queue, "running").is_empty());
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(
            log.contains("job 3-c failed: `axil auto-capture` failed"),
            "{log}"
        );

        // An unreadable job (a newer build's, say) is logged and set aside,
        // and runs nothing.
        std::fs::write(queue.join("4-d.job"), b"{nope").unwrap();
        let job = next_job(&queue).unwrap();
        let claim = JobClaim::new(&job);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(false)
        );
        assert_eq!(runner.steps.len(), 3);
        assert!(next_job(&queue).is_none());
        assert!(queue.join("interrupted/4-d.job").is_file(), "never deleted");
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(log.contains("job 4-d failed: unreadable job file"), "{log}");
    }

    /// A job is marked running only as its first write starts. A drainer
    /// that stops before then leaves it queued whole; once one has started,
    /// the job is in flight and its writes go on.
    #[test]
    fn a_job_is_claimed_only_as_its_first_write_starts() {
        let tmp = tempfile::tempdir().unwrap();
        let queue = tmp.path().join("hook-queue");
        std::fs::create_dir_all(&queue).unwrap();
        let job = queue.join("1-a.job");
        std::fs::write(&job, b"{}").unwrap();

        let claim = JobClaim::new(&job);
        assert!(!claim.start(false));
        assert_eq!(claim.state(), Claim::Withheld);
        assert!(!claim.start(true), "a withheld job stays withheld");
        assert!(job.is_file());

        let claim = JobClaim::new(&job);
        assert!(claim.start(true));
        assert!(queue.join("1-a.running").is_file());
        assert!(claim.start(false), "a job in flight goes on");
        assert!(claim.withhold());
        assert_eq!(claim.state(), Claim::Claimed);

        let gone = JobClaim::new(&queue.join("2-b.job"));
        assert!(!gone.start(true));
        assert_eq!(gone.state(), Claim::Lost);

        // A drainer stopping before the job's first write leaves it queued
        // and logs why; the read before that write ran, and runs again.
        std::fs::remove_file(queue.join("1-a.running")).unwrap();
        let db = tmp.path().join("memory.axil");
        let exe = Path::new("/nonexistent/axil");
        let close = queue.join("3-c.job");
        std::fs::write(&close, serde_json::to_vec(&close_session(None)).unwrap()).unwrap();
        let mut runner = Recorder::new(&queue);
        runner.stopping = true;
        let claim = JobClaim::new(&close);
        assert_eq!(run_job_file(&mut runner, exe, &db, &queue, &claim), None);
        assert_eq!(runner.steps.len(), 1, "{:?}", runner.steps);
        assert!(close.is_file());
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(
            log.contains(&format!("job 3-c left queued: {WITHHELD}")),
            "{log}"
        );
        assert!(!log.contains("failed"), "{log}");
    }

    /// A job a drainer that died left running is set aside, never run.
    #[test]
    fn an_interrupted_job_is_set_aside() {
        let tmp = tempfile::tempdir().unwrap();
        let queue = tmp.path().join("hook-queue");
        std::fs::create_dir_all(&queue).unwrap();
        std::fs::write(queue.join("1-a.running"), b"{}").unwrap();
        std::fs::write(queue.join("2-b.job"), b"{}").unwrap();
        set_aside_interrupted(&queue);
        assert!(queue.join("interrupted/1-a.running").is_file());
        assert_eq!(next_job(&queue), Some(queue.join("2-b.job")));
        assert!(queue_files(&queue, "running").is_empty());
    }

    /// A queued `deps refresh` records the hook's dependency paths, and a
    /// drainer's child runs with them, the hook's unset ones unset. A job
    /// that records none, as one queued before they were, leaves the
    /// child's.
    #[test]
    fn a_queued_deps_refresh_runs_with_the_hooks_dependency_paths() {
        let job = Job::axil(&["deps", "refresh"], None).in_deps_env();
        let Job::Axil { env: Some(env), .. } = &job else {
            panic!("{job:?}");
        };
        let want: Vec<(String, String)> = crate::DEPS_ENV
            .iter()
            .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)))
            .collect();
        assert_eq!(env, &want);
        let back: Job = serde_json::from_str(&serde_json::to_string(&job).unwrap()).unwrap();
        assert_eq!(back, job);
        let old: Job = serde_json::from_str(r#"{"op":"axil","args":["deps","refresh"]}"#).unwrap();
        assert_eq!(old, Job::axil(&["deps", "refresh"], None));

        let envs = |cmd: &Command| -> Vec<(String, Option<String>)> {
            let text = |s: &std::ffi::OsStr| s.to_str().unwrap().to_string();
            cmd.get_envs()
                .map(|(n, v)| (text(n), v.map(text)))
                .collect()
        };
        let mut cmd = Command::new("axil");
        cmd.env("GOPATH", "/drainer").env("CARGO_HOME", "/drainer");
        set_deps_env(&mut cmd, Some(&[("CARGO_HOME".into(), "/hook".into())]));
        let got = envs(&cmd);
        assert!(
            got.contains(&("CARGO_HOME".into(), Some("/hook".into()))),
            "{got:?}"
        );
        assert!(got.contains(&("GOPATH".into(), None)), "{got:?}");
        assert!(got.contains(&("GOMODCACHE".into(), None)), "{got:?}");
        let mut cmd = Command::new("axil");
        cmd.env("GOPATH", "/drainer");
        set_deps_env(&mut cmd, None);
        assert_eq!(envs(&cmd), [("GOPATH".into(), Some("/drainer".into()))]);
    }

    /// Each database file has a queue of its own; `memory.axil` keeps the
    /// name its queue always had.
    #[test]
    fn databases_in_one_directory_queue_apart() {
        let dir = Path::new("/p/.axil");
        assert_eq!(queue_dir(&dir.join("memory.axil")), dir.join("hook-queue"));
        assert_eq!(
            queue_dir(&dir.join("memory.axil.branch.exp")),
            dir.join("hook-queue.memory.axil.branch.exp")
        );
        assert_eq!(
            queue_dir(&dir.join("other.axil")),
            dir.join("hook-queue.other.axil")
        );
        // A name that is not text is not `memory.axil` either.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let odd = std::ffi::OsStr::from_bytes(b"odd\xff.axil");
            assert_eq!(
                queue_dir(&dir.join(odd)),
                dir.join("hook-queue.odd\u{fffd}.axil")
            );
        }
    }

    /// A job queued by a hook the database's daemon does not serve says so
    /// in its file, and still reads as the job it is for a drainer that
    /// ignores the mark.
    #[test]
    fn a_job_for_its_hooks_own_drainer_is_marked() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let queue = queue_dir(&db);
        let job = Job::axil(&["store", "decisions", "{}"], None);
        assert!(write_job(&db, &job, true));
        assert!(write_job(&db, &job, false));
        let files = queue_files(&queue, "job");
        assert_eq!(files.len(), 2);
        assert_eq!(files.iter().filter(|f| for_own_drainer(f)).count(), 1);
        for file in &files {
            let read: Job = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            assert_eq!(read, job);
        }
    }

    /// A drainer whose jobs the daemon leaves to it waits for the queue to
    /// be let go of, and gives up once none of those jobs is left, or at
    /// its deadline.
    #[test]
    fn a_drainer_waits_for_the_queue_to_be_handed_over() {
        let _serial = drain_lock_serial();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let queue = queue_dir(&db);
        let job = Job::axil(&["store", "decisions", "{}"], None);
        assert!(write_job(&db, &job, false));
        let held = DrainLock::acquire(&queue).expect("free lock");
        let later = Instant::now() + Duration::from_secs(10);
        assert!(
            wait_for_handover(&queue, later).is_none(),
            "none of its jobs queued: nothing to wait for"
        );

        assert!(write_job(&db, &job, true));
        let started = Instant::now();
        let deadline = started + Duration::from_millis(300);
        assert!(wait_for_handover(&queue, deadline).is_none());
        assert!(started.elapsed() >= Duration::from_millis(300));
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(log.contains("did not hand over the queue"), "{log}");

        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        let later = Instant::now() + Duration::from_secs(10);
        let taken = wait_for_handover(&queue, later);
        release.join().unwrap();
        assert!(taken.is_some(), "the queue let go of is taken");
    }

    /// The job file at `path`: its job and what it says beside it.
    fn read_job(path: &Path) -> (Job, JobMeta) {
        let body = std::fs::read(path).unwrap();
        (
            serde_json::from_slice(&body).unwrap(),
            serde_json::from_slice(&body).unwrap(),
        )
    }

    /// A step that gives up waiting for the database puts its job back in
    /// the queue under its own name, never deleting it: the steps that ran
    /// are recorded, with the `_sessions` row they stored, and the mark
    /// for the hook's own drainer is cleared. The next drainer runs only
    /// the steps left, from the one that gave up.
    #[test]
    fn a_step_the_database_stays_busy_for_goes_back_to_the_queue() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let exe = Path::new("/nonexistent/axil");
        let queue = queue_dir(&db);
        let job = close_session(None);
        assert!(write_job(&db, &job, true));
        let file = next_job(&queue).unwrap();
        let mut runner = Recorder::new(&queue);
        runner.busy = vec!["worker"];
        let claim = JobClaim::new(&file);
        assert_eq!(run_job_file(&mut runner, exe, &db, &queue, &claim), None);
        assert_eq!(claim.state(), Claim::Busy);
        let linked = cfg!(all(feature = "embed", feature = "graph"));
        assert_eq!(
            runner.steps.len(),
            3 + usize::from(linked),
            "{:?}",
            runner.steps
        );
        assert_eq!(runner.steps.last().unwrap(), "worker run");

        assert_eq!(
            queue_files(&queue, "job"),
            [file.clone()],
            "same name, same place"
        );
        assert!(queue_files(&queue, "running").is_empty());
        let (queued, meta) = read_job(&file);
        assert_eq!(queued, job);
        let mut done = vec!["store".to_string()];
        if linked {
            done.push("auto-link".into());
        }
        assert_eq!(
            meta,
            JobMeta {
                db_file: Some("memory.axil".into()),
                own_drainer: false,
                done,
                session_row: Some("01M4Z06PE0FK6QVKK92X7R6JPE".into()),
                busy_give_ups: 1,
                busy_at: None,
            }
        );
        assert!(!for_own_drainer(&file), "any drainer may take it now");
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(
            log.contains("queued again: the database was busy at `axil worker`"),
            "{log}"
        );
        assert!(log.contains("(1 of 3 give-ups)"), "{log}");
        assert!(!log.contains("failed"), "{log}");

        let mut runner = Recorder::new(&queue);
        let claim = JobClaim::new(&file);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(true)
        );
        assert_eq!(
            runner.steps,
            [
                "worker run",
                "beliefs --generate",
                "session-heal --session s1"
            ]
        );
        assert!(next_job(&queue).is_none());
        assert!(queue_files(&queue, "running").is_empty());
    }

    /// A job given up on a busy database by three drainers in turn is set
    /// aside in `interrupted/`, still `.job` and whole, never deleted; one
    /// that ran a step before is resumed past it, never running it again.
    #[test]
    fn a_job_the_database_stays_busy_for_is_set_aside_at_last() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let exe = Path::new("/nonexistent/axil");
        let queue = queue_dir(&db);
        let job = Job::axil(&["store", "decisions", "{}"], None);
        assert!(write_job(&db, &job, false));
        let file = next_job(&queue).unwrap();
        let name = file.file_name().unwrap().to_owned();
        for give_ups in 1..=BUSY_GIVE_UPS_MAX {
            let mut runner = Recorder::new(&queue);
            runner.busy = vec!["store"];
            let claim = JobClaim::new(&file);
            assert_eq!(run_job_file(&mut runner, exe, &db, &queue, &claim), None);
            assert_eq!(runner.steps, ["store decisions {}"]);
            if give_ups < BUSY_GIVE_UPS_MAX {
                assert_eq!(read_job(&file).1.busy_give_ups, give_ups);
            }
        }
        assert!(next_job(&queue).is_none());
        assert!(queue_files(&queue, "running").is_empty());
        let set_aside = queue.join("interrupted").join(&name);
        let (kept, meta) = read_job(&set_aside);
        assert_eq!(kept, job);
        assert_eq!(meta.busy_give_ups, BUSY_GIVE_UPS_MAX);
        assert!(meta.done.is_empty());
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(
            log.contains("set aside, not run again: the database was busy at `axil store` for 3 drainers in turn (steps done: none)"),
            "{log}"
        );

        // Moved back by hand, it runs from where it stopped.
        let close = close_session(None);
        let meta = JobMeta {
            done: vec!["store".into(), "auto-link".into(), "worker".into()],
            session_row: Some("01M4Z06PE0FK6QVKK92X7R6JPE".into()),
            busy_give_ups: BUSY_GIVE_UPS_MAX,
            ..JobMeta::default()
        };
        std::fs::write(&file, job_body(&close, &meta).unwrap()).unwrap();
        let mut runner = Recorder::new(&queue);
        let claim = JobClaim::new(&file);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(true)
        );
        assert_eq!(
            runner.steps,
            ["beliefs --generate", "session-heal --session s1"]
        );
    }

    /// `hook drain`'s runner: a child that finds the database busy for
    /// the whole wait gives the step up, and the job, claimed as that
    /// write started, goes back to the queue rather than being removed.
    #[cfg(unix)]
    #[test]
    fn a_drainer_child_that_finds_the_database_busy_leaves_the_job_queued() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        let exe = tmp.path().join("busy-axil");
        std::fs::write(
            &exe,
            "#!/bin/sh\necho 'Error: database busy: already opened for writing by another process' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let queue = queue_dir(&db);
        let job = Job::axil(&["store", "decisions", "{}"], None);
        assert!(write_job(&db, &job, true));
        let file = next_job(&queue).unwrap();
        let mut runner = SubprocessRunner::new(&exe, &db).busy_wait(Duration::from_millis(300));
        let claim = JobClaim::new(&file);
        let started = Instant::now();
        assert_eq!(run_job_file(&mut runner, &exe, &db, &queue, &claim), None);
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(claim.state(), Claim::Busy);
        assert_eq!(queue_files(&queue, "job"), [file.clone()]);
        let (queued, meta) = read_job(&file);
        assert_eq!(queued, job);
        assert_eq!(meta.busy_give_ups, 1);
        assert!(!meta.own_drainer);
    }

    /// A job names the database file it was queued for, and a drainer of
    /// another database's sets it aside, logged and never run; one for its
    /// own database runs whatever sits beside it.
    #[test]
    fn a_job_runs_only_on_the_database_it_names() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        std::fs::write(tmp.path().join("other.axil"), b"").unwrap();
        let exe = Path::new("/nonexistent/axil");
        let queue = queue_dir(&db);
        let job = Job::axil(&["store", "decisions", "{}"], None);
        assert!(write_job(&db, &job, false));
        let mine = next_job(&queue).unwrap();
        assert_eq!(read_job(&mine).1.db_file.as_deref(), Some("memory.axil"));
        let theirs = queue.join("0-theirs.job");
        let meta = JobMeta {
            db_file: Some("other.axil".into()),
            ..JobMeta::default()
        };
        std::fs::write(&theirs, job_body(&job, &meta).unwrap()).unwrap();

        let mut runner = Recorder::new(&queue);
        let claim = JobClaim::new(&theirs);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(false)
        );
        assert!(runner.steps.is_empty());
        assert!(queue.join("interrupted/0-theirs.job").is_file());
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(
            log.contains(
                "job 0-theirs set aside, not run: it was queued for other.axil, not memory.axil"
            ),
            "{log}"
        );

        let claim = JobClaim::new(&mine);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(true)
        );
        assert_eq!(runner.steps, ["store decisions {}"]);
        assert!(next_job(&queue).is_none());
    }

    /// The databases beside `memory.axil` are its branches and any other
    /// database, by name or by redb's header; its own companions, a
    /// branch's, a branch being made and the other files in `.axil/` are
    /// not.
    #[test]
    fn the_databases_beside_one_are_its_branches_and_other_databases() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let db = dir.join("memory.axil");
        let redb = |name: &str| {
            let mut bytes = REDB_MAGIC.to_vec();
            bytes.extend_from_slice(b"rest of the file");
            std::fs::write(dir.join(name), bytes).unwrap();
        };
        redb("memory.axil");
        for companion in [
            "memory.axil.vec",
            "memory.axil.graph",
            "memory.axil.ts",
            "memory.axil.vec.code",
            "memory.axil.reembed-bak",
            "memory.axil.branch.exp.vec",
            "memory.axil.branch.exp.staging-4242-1f3a0",
        ] {
            redb(companion);
        }
        std::fs::create_dir_all(dir.join("memory.axil.fts")).unwrap();
        std::fs::create_dir_all(dir.join("hook-queue")).unwrap();
        std::fs::create_dir_all(dir.join("run/memory.axil")).unwrap();
        std::fs::create_dir_all(dir.join("backup/other.axil")).unwrap();
        for other in [
            "axil.toml",
            "index-rust.scip",
            "index-refresh.lock",
            "memory.axil.helpers.ts",
            "version",
        ] {
            std::fs::write(dir.join(other), b"not a database").unwrap();
        }
        assert_eq!(other_databases(&db), Vec::<String>::new());

        redb("memory.axil.branch.exp");
        std::fs::write(dir.join("notes.axil"), b"").unwrap();
        redb("scratch.db");
        assert_eq!(
            other_databases(&db),
            ["memory.axil.branch.exp", "notes.axil", "scratch.db"]
        );
    }

    /// A job an older build queued names no database. In `hook-queue/` it
    /// runs on `memory.axil` only while no other database sits beside it,
    /// and is otherwise set aside, logged and never run, since every
    /// database in the directory queued there; in another database's own
    /// queue it is that database's, and runs.
    #[test]
    fn a_job_naming_no_database_runs_where_it_can_only_be_for_this_one() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.axil");
        std::fs::write(&db, REDB_MAGIC).unwrap();
        std::fs::write(tmp.path().join("memory.axil.vec"), REDB_MAGIC).unwrap();
        let exe = Path::new("/nonexistent/axil");
        let queue = queue_dir(&db);
        std::fs::create_dir_all(&queue).unwrap();
        let legacy = |name: &str| {
            let path = queue.join(format!("{name}.job"));
            let job = Job::axil(&["store", "decisions", name], None);
            std::fs::write(&path, serde_json::to_vec(&job).unwrap()).unwrap();
            assert_eq!(read_job(&path).1.db_file, None);
            path
        };
        let mut runner = Recorder::new(&queue);
        let job = legacy("1-alone");
        let claim = JobClaim::new(&job);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(true)
        );
        assert_eq!(runner.steps, ["store decisions 1-alone"]);

        let branch = tmp.path().join("memory.axil.branch.exp");
        std::fs::write(&branch, REDB_MAGIC).unwrap();
        let job = legacy("2-beside-a-branch");
        let claim = JobClaim::new(&job);
        assert_eq!(
            run_job_file(&mut runner, exe, &db, &queue, &claim),
            Some(false)
        );
        assert_eq!(runner.steps.len(), 1, "{:?}", runner.steps);
        assert!(queue.join("interrupted/2-beside-a-branch.job").is_file());
        let log = std::fs::read_to_string(queue.join("drain.log")).unwrap();
        assert!(
            log.contains("job 2-beside-a-branch set aside, not run: an older axil queued it without naming its database, which may be any of memory.axil, memory.axil.branch.exp"),
            "{log}"
        );

        // The branch's own queue: a job there naming no database is the
        // branch's, whatever sits beside it.
        let queue = queue_dir(&branch);
        std::fs::create_dir_all(&queue).unwrap();
        let path = queue.join("3-the-branchs.job");
        let job = Job::axil(&["store", "decisions", "branch"], None);
        std::fs::write(&path, serde_json::to_vec(&job).unwrap()).unwrap();
        let mut runner = Recorder::new(&queue);
        let claim = JobClaim::new(&path);
        assert_eq!(
            run_job_file(&mut runner, exe, &branch, &queue, &claim),
            Some(true)
        );
        assert_eq!(runner.steps, ["store decisions branch"]);
    }
}
