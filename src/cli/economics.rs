//! `axil economics`: the tokens the Claude Code sessions of a project took, and
//! how much of the text in them is Axil's.
//!
//! Claude Code writes each session to a file, with the tokens of every request
//! as its API counted them. These files are only read, and only counts leave
//! this module: no text of a session is stored or shown. Nothing is recorded in
//! the database either, so a search stays a read, and old sessions count too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{bail, Context, Result};
use axildb::entity::AXIL_COMMANDS;
use axildb::token::{TokenEstimator, DEFAULT_TOKEN_ESTIMATOR};
use regex::Regex;
use serde_json::{json, Value};

use crate::{is_axil_hook_command, Output, OutputFormat};

const TOKENS_BASIS: &str = "measured: the counts Claude Code recorded for each request";

const AXIL_BASIS: &str = "estimate: ~4 chars/token over what Axil's hooks added and the whole \
    output of each command line that runs axil, which can be from other programs too. \
    share_of_input counts a text again for each later request, until the conversation is \
    compacted";

const NOT_IN_HERE: &str = "What Axil saved is not in here: nobody knows what the agent would \
    have read without it";

/// Tokens as the API counts them.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Tokens {
    input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
}

impl Tokens {
    fn of(usage: &Value) -> Self {
        let count = |name: &str| usage[name].as_u64().unwrap_or(0);
        Self {
            input: count("input_tokens"),
            cache_write: count("cache_creation_input_tokens"),
            cache_read: count("cache_read_input_tokens"),
            output: count("output_tokens"),
        }
    }

    fn add(&mut self, other: Self) {
        self.input += other.input;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.output += other.output;
    }

    /// What the model read for the first time.
    fn new_input(&self) -> u64 {
        self.input + self.cache_write
    }

    fn json(&self) -> Value {
        json!({
            "new_input": self.new_input(),
            "reread_input": self.cache_read,
            "output": self.output,
        })
    }
}

/// A command of Axil an agent ran, and when.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(feature = "indexer"), allow(dead_code))]
pub(crate) struct Run {
    pub(crate) command: String,
    pub(crate) at: String,
}

/// What the file of one session, or of one of its subagents, says.
#[derive(Debug, Default)]
struct Session {
    id: String,
    last_used: String,
    requests: u64,
    compactions: usize,
    models: BTreeMap<String, Tokens>,
    subagents: usize,
    subagent_tokens: Tokens,
    runs: Vec<Run>,
    /// Texts of Axil's hooks, and the tokens in them and in the output of its
    /// commands.
    hook_texts: usize,
    hook_tokens: u64,
    command_tokens: u64,
    /// The same tokens, once for each request that had them.
    axil_input: u64,
    /// Hooks of Axil that were stopped because they took too long.
    late_hooks: usize,
}

impl Session {
    fn tokens(&self) -> Tokens {
        let mut all = Tokens::default();
        self.models.values().for_each(|tokens| all.add(*tokens));
        all
    }

    /// Axil's part of what the model read, in percent.
    fn share(&self) -> f64 {
        let tokens = self.tokens();
        percent(self.axil_input, tokens.new_input() + tokens.cache_read)
    }

    fn json(&self) -> Value {
        let models = self.models.iter();
        let models = models.map(|(name, tokens)| (name.clone(), tokens.json()));
        let mut session = json!({
            "session": self.id,
            "last_used": self.last_used,
            "requests": self.requests,
            "compactions": self.compactions,
            "tokens": self.tokens().json(),
            "models": models.collect::<serde_json::Map<_, _>>(),
            "axil": {
                "share_of_input_percent": self.share(),
                "hook_texts": self.hook_texts,
                "hook_tokens": self.hook_tokens,
                "command_tokens": self.command_tokens,
                "commands": counts(&self.runs),
                "late_hooks": self.late_hooks,
            },
        });
        if self.subagents > 0 {
            session["subagents"] = json!({
                "count": self.subagents,
                "tokens": self.subagent_tokens.json(),
            });
        }
        session
    }
}

fn percent(part: u64, all: u64) -> f64 {
    match all {
        0 => 0.0,
        all => (part as f64 * 1000.0 / all as f64).round() / 10.0,
    }
}

/// How often each command was run.
pub(crate) fn counts(runs: &[Run]) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for run in runs {
        *counts.entry(&run.command[..]).or_insert(0) += 1;
    }
    counts
}

/// The commands of Axil in a command line of a shell.
fn axil_commands(line: &str) -> Vec<String> {
    static AXIL: OnceLock<Regex> = OnceLock::new();
    // Where a program can stand, after variables that are set for it. In
    // `git commit -m "axil jobs: …"` it is a word.
    let axil = AXIL.get_or_init(|| {
        Regex::new(
            r#"(?m)(?:^|[;&|(]|\b(?:do|then|else|time|nice|timeout\s+\S+)\s)\s*(?:\w+=\S*\s+)*["']?(?:[^\s"';&|()]*[/\\])?axil(?:\.exe)?["']?((?:[ \t]+[^\s;&|()]+){1,8})"#,
        )
        .expect("the pattern is valid")
    });
    axil.captures_iter(line)
        .filter_map(|found| {
            // Options such as `--db PATH` can come first.
            let mut words = found[1].split_whitespace();
            let is_command = |word: &&str| AXIL_COMMANDS.binary_search(word).is_ok();
            words.find(is_command).map(str::to_owned)
        })
        .collect()
}

/// The text a hook of Axil gave to the model, if this is one: `stdout` is plain
/// text or, as for tools, JSON.
fn hook_text(attachment: &Value) -> Option<String> {
    let text = |name: &str| attachment[name].as_str().unwrap_or_default();
    let said = match text("stdout") {
        "" => text("content"),
        stdout => stdout,
    };
    let context = serde_json::from_str::<Value>(said).ok().and_then(|said| {
        let own = &said["additionalContext"];
        let own = own
            .as_str()
            .or(said["hookSpecificOutput"]["additionalContext"].as_str());
        own.map(str::to_owned)
    });
    let is_json = said.trim_start().starts_with('{');
    let context = match context {
        None if is_json => return None,
        None => said.to_owned(),
        Some(context) => context,
    };
    // Some versions of Claude Code don't write the command down. These are the
    // starts of all that Axil's hooks say, also in older versions.
    let starts = [
        "<context source=\"axil\">",
        "📎 AXIL",
        "⚠️ AXIL",
        "=== Axil Boot Context ===",
        "A task was marked completed and nothing was stored in Axil",
    ];
    let is_axils = is_axil_hook_command(text("command"))
        || starts.iter().any(|start| context.starts_with(start));
    (is_axils && !context.trim().is_empty()).then_some(context)
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

/// Whether a line of a session file is of use here. Most are not, and some are
/// megabytes.
fn counts_for_tokens(line: &str) -> bool {
    let kinds = [
        "\"assistant\"",
        "\"tool_result\"",
        "\"hook_success\"",
        "\"hook_cancelled\"",
        "\"compact_boundary\"",
    ];
    kinds.iter().any(|kind| line.contains(kind))
}

/// The same if only the commands of Axil are wanted.
#[cfg(feature = "indexer")]
fn can_run_axil(line: &str) -> bool {
    line.contains("\"tool_use\"") && line.contains("axil")
}

/// Read the lines of the session file at `path` that `is_wanted`. Those that
/// can't be read are left out: the last one can be half written.
fn read(path: &Path, is_wanted: fn(&str) -> bool) -> Result<Session> {
    let file = std::fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    let id = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut session = Session {
        id: id.into_owned(),
        ..Session::default()
    };
    // A message has a line for each of its parts, all with the same usage.
    let mut messages: HashMap<String, (String, Tokens)> = HashMap::new();
    // The ids of the tool calls that ran Axil.
    let mut calls: HashSet<String> = HashSet::new();
    // Tokens of Axil, after how many requests and compactions they came.
    let mut added: Vec<(u64, usize, u64)> = Vec::new();
    // After how many requests each compaction was.
    let mut compacted: Vec<u64> = Vec::new();

    let mut lines = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if lines.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let wanted = std::str::from_utf8(&line)
            .ok()
            .filter(|line| is_wanted(line));
        let Some(Ok(entry)) = wanted.map(serde_json::from_str::<Value>) else {
            continue;
        };
        let at = entry["timestamp"].as_str().unwrap_or_default();
        if at > &session.last_used[..] {
            session.last_used = at.to_owned();
        }
        let mut add = |text: &str| {
            let tokens = DEFAULT_TOKEN_ESTIMATOR.estimate_tokens(text) as u64;
            added.push((messages.len() as u64, compacted.len(), tokens));
            tokens
        };
        let message = &entry["message"];
        let parts = message["content"].as_array().into_iter().flatten();
        match entry["type"].as_str().unwrap_or_default() {
            "assistant" => {
                for part in parts.filter(|part| part["type"] == "tool_use") {
                    let name = part["name"].as_str().unwrap_or_default();
                    let commands = match name.strip_prefix("mcp__axil__") {
                        Some(tool) => vec![format!("mcp {tool}")],
                        None => {
                            let line = part["input"]["command"].as_str().unwrap_or_default();
                            axil_commands(line)
                        }
                    };
                    if commands.is_empty() {
                        continue;
                    }
                    calls.insert(part["id"].as_str().unwrap_or_default().to_owned());
                    let at = at.to_owned();
                    let runs = commands.into_iter().map(|command| Run {
                        command,
                        at: at.clone(),
                    });
                    session.runs.extend(runs);
                }
                let tokens = Tokens::of(&message["usage"]);
                // Claude Code writes messages of its own too, which cost nothing.
                if let (Some(id), true) = (message["id"].as_str(), tokens != Tokens::default()) {
                    let model = message["model"].as_str().unwrap_or("unknown").to_owned();
                    messages.insert(id.to_owned(), (model, tokens));
                }
            }
            "user" => {
                for part in parts.filter(|part| part["type"] == "tool_result") {
                    let id = part["tool_use_id"].as_str().unwrap_or_default();
                    if calls.contains(id) {
                        session.command_tokens += add(&text_of(&part["content"]));
                    }
                }
            }
            "attachment" => {
                let attachment = &entry["attachment"];
                match attachment["type"].as_str().unwrap_or_default() {
                    "hook_success" => {
                        if let Some(text) = hook_text(attachment) {
                            session.hook_texts += 1;
                            session.hook_tokens += add(&text);
                        }
                    }
                    "hook_cancelled" => {
                        let command = attachment["command"].as_str().unwrap_or_default();
                        session.late_hooks += usize::from(is_axil_hook_command(command));
                    }
                    _ => {}
                }
            }
            "system" if entry["subtype"] == "compact_boundary" => {
                compacted.push(messages.len() as u64);
            }
            _ => {}
        }
    }

    session.requests = messages.len() as u64;
    session.compactions = compacted.len();
    for (model, tokens) in messages.into_values() {
        session.models.entry(model).or_default().add(tokens);
    }
    for (at, compaction, tokens) in added {
        let end = compacted.get(compaction).copied();
        let requests = end.unwrap_or(session.requests).saturating_sub(at);
        session.axil_input += tokens * requests;
    }
    Ok(session)
}

/// The session at `path`, with its subagents.
fn read_all(path: &Path, is_wanted: fn(&str) -> bool) -> Result<Session> {
    let mut session = read(path, is_wanted)?;
    let folder = path.with_extension("").join("subagents");
    for file in session_files(&folder) {
        let subagent = read(&file, is_wanted)?;
        session.subagents += 1;
        session.subagent_tokens.add(subagent.tokens());
        session.runs.extend(subagent.runs);
    }
    Ok(session)
}

/// The session files in `folder`, the one used last first.
fn session_files(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let files = entries.filter_map(|entry| {
        let path = entry.path();
        let is_session = path.extension().is_some_and(|end| end == "jsonl");
        let changed = entry.metadata().ok()?.modified().ok()?;
        is_session.then_some((changed, path))
    });
    let mut files: Vec<_> = files.collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.into_iter().map(|(_, path)| path).collect()
}

/// The folder in which Claude Code keeps the sessions of `project`: named by its
/// path, with a `-` for all that is no letter or digit.
fn folder_of(project: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let home = home.or_else(|| Some(axildb::config::home_dir()?.join(".claude")))?;
    folder_in(&home.join("projects"), project)
}

fn folder_in(projects: &Path, project: &Path) -> Option<PathBuf> {
    let project = project.to_string_lossy();
    let project = project.strip_prefix(r"\\?\").unwrap_or(&project);
    let name: String = project
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let exact = projects.join(&name);
    if exact.is_dir() {
        return Some(exact);
    }
    // On Windows the drive can be `d:` or `D:`.
    let entries = std::fs::read_dir(projects).ok()?.flatten();
    let mut folders = entries.map(|entry| entry.path());
    folders.find(|path| {
        let own = path.file_name().unwrap_or_default().to_string_lossy();
        cfg!(windows) && own.eq_ignore_ascii_case(&name) && path.is_dir()
    })
}

/// The project a database belongs to: the folder with its `.axil`.
fn project_of(db: &Path) -> PathBuf {
    let db = axildb::config::absolute_path(db);
    let folder = db.parent().unwrap_or(&db);
    match (folder.file_name(), folder.parent()) {
        (Some(name), Some(project)) if name == ".axil" => project.to_owned(),
        _ => folder.to_owned(),
    }
}

/// The commands of Axil that agents ran in the Claude Code sessions of the
/// project of `db` since `since`, an RFC 3339 time, and in how many sessions.
/// `None` if it has no such sessions.
#[cfg(feature = "indexer")]
pub(crate) fn runs_since(
    db: &Path,
    since: chrono::DateTime<chrono::Utc>,
) -> Option<(usize, Vec<Run>)> {
    let folder = folder_of(&project_of(db))?;
    let is_recent = |path: &PathBuf| {
        let changed = std::fs::metadata(path).and_then(|meta| meta.modified());
        changed.is_ok_and(|changed| chrono::DateTime::<chrono::Utc>::from(changed) >= since)
    };
    let files: Vec<PathBuf> = session_files(&folder)
        .into_iter()
        .filter(is_recent)
        .collect();
    let sessions = files
        .iter()
        .filter_map(|file| read_all(file, can_run_axil).ok());
    let runs = sessions.flat_map(|session| session.runs);
    let is_since = |run: &Run| {
        let at = chrono::DateTime::parse_from_rfc3339(&run.at);
        at.is_ok_and(|at| at >= since)
    };
    Some((files.len(), runs.filter(is_since).collect()))
}

/// Report on the last `most` sessions in `folder`, or in that of the project of
/// `db`.
pub(crate) fn run(
    db: impl FnOnce() -> Result<PathBuf>,
    folder: Option<PathBuf>,
    most: usize,
    out: &Output,
) -> Result<()> {
    let folder = match folder {
        Some(folder) => folder,
        None => {
            let project = match db() {
                Ok(db) => project_of(&db),
                Err(_) => std::env::current_dir()?,
            };
            folder_of(&project).with_context(|| {
                format!(
                    "Claude Code has no sessions of {}. `axil economics` can read only those of \
                     Claude Code so far; --sessions-dir names another folder with its session files",
                    project.display()
                )
            })?
        }
    };
    let files = session_files(&folder);
    if files.is_empty() {
        bail!("no session files (*.jsonl) in {}", folder.display());
    }
    let mut sessions = Vec::new();
    for file in &files {
        if sessions.len() == most {
            break;
        }
        let session = read_all(file, counts_for_tokens)?;
        // One that was opened and left has nothing to tell.
        if session.requests > 0 {
            sessions.push(session);
        }
    }
    match out.format {
        OutputFormat::Table => outln!("{}", table(&sessions, files.len())),
        _ => out.print(&report(&sessions, files.len())),
    }
    Ok(())
}

/// The tokens and Axil's part of all `sessions`.
fn total(sessions: &[Session]) -> (Tokens, u64) {
    let mut tokens = Tokens::default();
    sessions.iter().for_each(|s| tokens.add(s.tokens()));
    (tokens, sessions.iter().map(|s| s.axil_input).sum())
}

fn report(sessions: &[Session], of: usize) -> Value {
    let (tokens, axil) = total(sessions);
    json!({
        "sessions": sessions.iter().map(Session::json).collect::<Vec<_>>(),
        "of": of,
        "total": {
            "tokens": tokens.json(),
            "axil_share_of_input_percent": percent(axil, tokens.new_input() + tokens.cache_read),
        },
        "tokens_basis": TOKENS_BASIS,
        "axil_basis": AXIL_BASIS,
        "note": NOT_IN_HERE,
    })
}

/// `1234567` as `1.2M`.
fn short(count: u64) -> String {
    match count {
        0..=9_999 => count.to_string(),
        10_000..=999_499 => format!("{:.0}k", count as f64 / 1e3),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}

fn table(sessions: &[Session], of: usize) -> String {
    let head = [
        "Session",
        "Last used",
        "Requests",
        "New input",
        "Re-read",
        "Output",
        "Axil's part",
        "Late hooks",
    ];
    let mut rows = vec![head.map(str::to_owned)];
    rows.extend(sessions.iter().map(|session| {
        let tokens = session.tokens();
        [
            session.id.chars().take(8).collect(),
            session.last_used.chars().take(10).collect(),
            session.requests.to_string(),
            short(tokens.new_input()),
            short(tokens.cache_read),
            short(tokens.output),
            format!("~{} %", session.share()),
            session.late_hooks.to_string(),
        ]
    }));
    let (tokens, axil) = total(sessions);
    rows.push([
        "all".to_owned(),
        String::new(),
        sessions.iter().map(|s| s.requests).sum::<u64>().to_string(),
        short(tokens.new_input()),
        short(tokens.cache_read),
        short(tokens.output),
        format!(
            "~{} %",
            percent(axil, tokens.new_input() + tokens.cache_read)
        ),
        sessions
            .iter()
            .map(|s| s.late_hooks)
            .sum::<usize>()
            .to_string(),
    ]);
    let width = |column: usize| rows.iter().map(|row| row[column].len()).max().unwrap_or(0);
    let widths: [usize; 8] = std::array::from_fn(width);
    let mut text = format!("{} of {of} sessions of Claude Code\n\n", sessions.len());
    for row in &rows {
        let cells = row.iter().zip(widths).enumerate();
        let cells = cells.map(|(column, (cell, width))| match column {
            0 | 1 => format!("{cell:<width$}"),
            _ => format!("{cell:>width$}"),
        });
        text.push_str(cells.collect::<Vec<_>>().join("  ").trim_end());
        text.push('\n');
    }
    let subagents: usize = sessions.iter().map(|s| s.subagents).sum();
    if subagents > 0 {
        let mut tokens = Tokens::default();
        sessions.iter().for_each(|s| tokens.add(s.subagent_tokens));
        text.push_str(&format!(
            "\nNot in these rows: {subagents} subagents, {} new input, {} re-read, {} output.\n",
            short(tokens.new_input()),
            short(tokens.cache_read),
            short(tokens.output)
        ));
    }
    text.push_str(&format!(
        "\nTokens are {TOKENS_BASIS}.\nAxil's part is an {AXIL_BASIS}.\n{NOT_IN_HERE}."
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::axil_commands as commands;

    #[test]
    fn commands_are_found_where_a_program_can_stand() {
        assert_eq!(commands("axil recall \"x\" --top-k 3"), ["recall"]);
        let all = "cd /p && AXIL_DB=x.axil axil --db y.axil store notes '{}' 2>&1 | tail -1\n\
                   for q in a b; do ./target/release/axil code-search \"$q\"; done; \
                   echo $(timeout 60 'C:/Program/axil.exe' jobs)";
        // A program in quotes with a blank in its path is not found.
        assert_eq!(commands(all), ["store", "code-search", "jobs"]);
        for other in [
            "git commit -m \"axil jobs: a fix\"",
            "cat docs/axil recall.md",
            "axil --version",
            "axildb recall",
            "myaxil recall",
        ] {
            assert!(commands(other).is_empty(), "{other}");
        }
    }

    fn line(value: Value) -> String {
        format!("{value}\n")
    }

    fn said(id: &str, tokens: [u64; 4], parts: Value) -> String {
        let [input, write, read, output] = tokens;
        line(json!({
            "type": "assistant", "timestamp": "2026-12-29T01:00:00.000Z",
            "message": {"id": id, "model": "claude-opus-5-6", "content": parts, "usage": {
                "input_tokens": input, "cache_creation_input_tokens": write,
                "cache_read_input_tokens": read, "output_tokens": output,
            }},
        }))
    }

    fn hook(event: &str, command: &str, stdout: &str) -> String {
        line(
            json!({"type": "attachment", "timestamp": "2026-12-29T01:00:01.000Z", "attachment": {
                "type": "hook_success", "hookEvent": event, "command": command, "stdout": stdout,
            }}),
        )
    }

    /// A folder with one session of four requests, a compaction after the third,
    /// and a subagent.
    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let shell = |id: &str, command: &str| json!([{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]);
        let result = |id: &str, text: Value| {
            line(json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": text}
            ]}}))
        };
        let axil = r#""C:\Users\a b\axil.exe" hook run --dialect claude"#;
        let context = json!({"hookSpecificOutput": {"additionalContext": "b".repeat(80)}});
        let session = [
            // 10 tokens, in the requests 1, 2 and 3.
            hook("UserPromptSubmit", axil, &"a".repeat(40)),
            hook("UserPromptSubmit", "other.sh", &"o".repeat(4000)),
            // One message in two lines.
            said(
                "m1",
                [5, 100, 0, 7],
                json!([{"type": "text", "text": "I ask Axil."}]),
            ),
            said("m1", [5, 100, 0, 7], shell("t1", "axil recall x")),
            // 20 tokens, in 2 and 3.
            hook("PreToolUse", axil, &context.to_string()),
            hook("PostToolUse", axil, "{\"async\":true}"),
            // 30 tokens, in 2 and 3.
            result("t1", json!("c".repeat(120))),
            said("m2", [5, 50, 105, 8], shell("t2", "ls")),
            result("t2", json!("d".repeat(9000))),
            said("m3", [5, 60, 160, 9], json!([])),
            line(json!({"type": "system", "subtype": "compact_boundary"})),
            line(json!({"type": "attachment", "attachment": {
                "type": "hook_cancelled", "command": axil,
            }})),
            // 40 tokens, in 4.
            hook(
                "UserPromptSubmit",
                "command hook",
                &format!("<context source=\"axil\">{}", "e".repeat(137)),
            ),
            said(
                "m4",
                [5, 70, 20, 10],
                json!([
                    {"type": "tool_use", "id": "t3", "name": "mcp__axil__recall", "input": {}}
                ]),
            ),
            // Nobody has read this yet.
            result("t3", json!([{"type": "text", "text": "f".repeat(4)}])),
            line(json!({"type": "assistant", "message": {
                "id": "own", "model": "<synthetic>", "content": [], "usage": {"input_tokens": 0},
            }})),
            "{\"type\":\"assist".to_owned(),
        ];
        std::fs::write(dir.path().join("s1.jsonl"), session.concat()).unwrap();
        let subagents = dir.path().join("s1/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        let subagent = said("n1", [1, 2, 3, 4], shell("u1", "axil store notes '{}'"));
        std::fs::write(subagents.join("agent-a.jsonl"), subagent).unwrap();
        dir
    }

    #[test]
    fn a_session_is_counted_as_by_hand() {
        let dir = folder();
        let path = dir.path().join("s1.jsonl");
        let session = read_all(&path, counts_for_tokens).unwrap();
        let tokens = Tokens {
            input: 20,
            cache_write: 280,
            cache_read: 285,
            output: 34,
        };
        assert_eq!((session.requests, session.compactions), (4, 1));
        assert_eq!(session.tokens(), tokens);
        assert_eq!(session.models.len(), 1);
        assert_eq!((session.hook_texts, session.hook_tokens), (3, 70));
        assert_eq!((session.command_tokens, session.late_hooks), (31, 1));
        assert_eq!(session.axil_input, 10 * 3 + 20 * 2 + 30 * 2 + 40);
        assert_eq!(session.share(), 29.1); // 170 of 585
        let own = Tokens {
            input: 1,
            cache_write: 2,
            cache_read: 3,
            output: 4,
        };
        assert_eq!((session.subagents, session.subagent_tokens), (1, own));
        let runs = counts(&session.runs);
        let runs: Vec<(&str, usize)> = runs.into_iter().collect();
        assert_eq!(runs, [("mcp recall", 1), ("recall", 1), ("store", 1)]);
        assert_eq!(session.last_used, "2026-12-29T01:00:01.000Z");
        #[cfg(feature = "indexer")]
        assert_eq!(read_all(&path, can_run_axil).unwrap().runs, session.runs);
    }

    #[test]
    fn a_report_names_its_basis_and_no_text_of_the_session() {
        let dir = folder();
        let sessions = [read_all(&dir.path().join("s1.jsonl"), counts_for_tokens).unwrap()];
        let json = report(&sessions, 3);
        assert_eq!(json["total"]["tokens"]["new_input"], 300);
        assert_eq!(json["total"]["axil_share_of_input_percent"], 29.1);
        assert!(json["axil_basis"].as_str().unwrap().starts_with("estimate"));
        let table = table(&sessions, 3);
        assert!(table.starts_with("1 of 3 sessions"), "{table}");
        assert!(
            table.contains("~29.1 %") && table.contains("1 subagents"),
            "{table}"
        );
        for shown in [json.to_string(), table] {
            assert!(
                !shown.contains("I ask Axil") && !shown.contains("aaaa"),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_text_of_axils_hooks_is_known_without_the_command() {
        let said = |command: &str, stdout: &str| {
            hook_text(&json!({"command": command, "stdout": stdout})).is_some()
        };
        assert!(said("command hook", crate::BOOT_NARRATIVE_HEADER));
        assert!(said("command hook", crate::hook_brain::STORE_REMINDER));
        assert!(said("axil hook run", "anything"));
        assert!(!said("command hook", "notes on AXIL and its hooks"));
        assert!(!said("axil hook run", " "));
    }

    #[test]
    fn the_folder_of_a_project_is_named_by_its_path() {
        let projects = tempfile::tempdir().unwrap();
        let own = projects.path().join("d--github-my-app");
        std::fs::create_dir(&own).unwrap();
        let found = |path: &str| folder_in(projects.path(), Path::new(path));
        assert_eq!(found(r"d:\github\my.app").as_ref(), Some(&own));
        assert_eq!(found(r"\\?\d:\github\my.app").as_ref(), Some(&own));
        // On a Mac too, names often don't tell large from small letters.
        let is_same = cfg!(windows) || projects.path().join("D--github-my-app").is_dir();
        assert_eq!(found(r"D:\github\my.app").is_some(), is_same);
        assert_eq!(found(r"d:\github\other"), None);
        let db = Path::new("/w/app/.axil/memory.axil");
        assert!(project_of(db).ends_with("w/app"));
        assert!(project_of(Path::new("/w/app/files.axil")).ends_with("w/app"));
    }

    #[test]
    fn large_counts_are_short() {
        let all = [999, 9_999, 12_345, 999_499, 999_500, 757_111_773].map(short);
        assert_eq!(all, ["999", "9999", "12k", "999k", "1.0M", "757.1M"]);
    }
}
