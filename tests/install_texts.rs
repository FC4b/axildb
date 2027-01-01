//! What `axil install` and `axil sync` put in front of an agent, and what they
//! take away again from older versions.

// Runs the program with everything a default build has.
#![cfg(feature = "default")]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (root, home) = (dir.path().join("project"), dir.path().join("home"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        Self {
            _dir: dir,
            root,
            home,
        }
    }

    fn axil(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_axil"))
            .current_dir(&self.root)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove("AXIL_DB")
            .env("AXIL_DAEMON", "off")
            .env("AXIL_PROJECTS", "off")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn rules(&self) -> Vec<Value> {
        let rules = self.axil(&["--format", "json", "list", "rules"]);
        serde_json::from_str(&rules).unwrap()
    }

    /// Change the text of the pinned rule and keep the rest of the record.
    fn rewrite_rule(&self, text: &str) {
        let rule = &self.rules()[0];
        let mut data = rule["data"].clone();
        data["rule"] = json!(text);
        self.axil(&["update", rule["id"].as_str().unwrap(), &data.to_string()]);
        assert_eq!(self.rules()[0]["data"], data);
    }

    /// What the hook puts in front of an agent that has the instructions.
    fn session_start(&self) -> String {
        self.axil(&["boot", "--boot-format", "narrative", "--instructed"])
    }

    fn install(&self) {
        self.axil(&["install", "--claude-code", "--local", "--no-agents-md"]);
    }

    /// Where installs up to 4.2.0 put their note.
    fn old_memory_dir(&self) -> PathBuf {
        let slug = self.root.canonicalize().unwrap();
        let slug = slug.to_string_lossy().replace('/', "-");
        self.home.join(".claude/projects").join(slug).join("memory")
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn a_fresh_install_says_little_and_writes_nothing_into_the_users_memory() {
    let project = Project::new();
    project.install();

    let rules = project.rules();
    assert_eq!(rules.len(), 1, "{rules:?}");
    let rule = rules[0]["data"]["rule"].as_str().unwrap();
    assert!(rule.len() < 300, "{rule}");

    assert!(!project.old_memory_dir().exists());
    assert!(!project.home.join(".claude/projects").exists());
    let skills = project.root.join(".claude/skills");
    assert!(skills.join("axil/SKILL.md").exists());
    assert!(!skills.join("axil-diagnose").exists());
}

/// An agent sends all of it again with each request.
#[test]
fn what_every_request_carries_is_short() {
    let project = Project::new();
    project.install();
    let instructions = read(&project.root.join(".claude/CLAUDE.md"));
    let length = instructions.chars().count();
    assert!(length < 1200, "{length} characters: {instructions}");

    // The skills that only the user starts aren't described to the agent.
    let skills = std::fs::read_dir(project.root.join(".claude/skills")).unwrap();
    let described = skills
        .map(|skill| skill.unwrap().path())
        .filter(|skill| {
            let text = read(&skill.join("SKILL.md")).replace("\r\n", "\n");
            let head = text.split("\n---\n").next().unwrap();
            !head.contains("\ndisable-model-invocation: true")
        })
        .count();
    assert!(described <= 3, "{described} skills");
}

#[test]
fn a_session_starts_without_what_the_instructions_say_already() {
    let project = Project::new();
    project.install();
    assert_eq!(project.session_start(), "");
    // Without the instructions, the rule is all that tells of Axil.
    let text = project.axil(&["boot", "--boot-format", "narrative"]);
    assert!(text.contains("Axil has this project's decisions"), "{text}");

    project.axil(&["store", "decisions", r#"{"summary":"Prices are in cents"}"#]);
    let text = project.session_start();
    assert!(text.contains("Prices are in cents"), "{text}");
    assert!(!text.contains("pinned"), "{text}");

    // The user's own rule is news.
    project.rewrite_rule("Ask before you touch billing.");
    let text = project.session_start();
    assert!(text.contains("Ask before you touch billing."), "{text}");

    // The rule of an older version says what the new instructions say too.
    project.rewrite_rule("Always consult Axil first. Before any repo-discovery run `axil boot`.");
    let text = project.session_start();
    assert!(!text.contains("consult Axil"), "{text}");
}

#[test]
fn a_prompt_comes_without_what_the_instructions_say_already() {
    let project = Project::new();
    project.install();
    let prompt = "Does Axil have the decisions of this project and its past errors?";
    let recall = ["recall", prompt, "--recall-format", "context-block"];
    let text = project.axil(&recall);
    assert!(text.contains("Axil has this project's decisions"), "{text}");
    assert_eq!(project.axil(&[&recall[..], &["--instructed"]].concat()), "");
}

#[test]
fn sync_replaces_the_long_texts_of_an_older_version() {
    let project = Project::new();
    project.install();

    // As version 4.2.0 left it.
    std::fs::write(project.root.join(".axil/version"), "4.2.0-old").unwrap();
    project.rewrite_rule(
        "Always consult Axil first. Before any repo-discovery (rg/grep) run `axil boot`.",
    );
    let claude_md = project.root.join(".claude/CLAUDE.md");
    let long = "## Axil Agent Brain\n\n### MANDATORY: Store after every completed unit of work\n";
    std::fs::write(&claude_md, format!("# Ours\n\nUse tabs.\n\n{long}")).unwrap();
    let memory = project.old_memory_dir();
    std::fs::create_dir_all(&memory).unwrap();
    let note = memory.join("feedback_axil_proactive.md");
    std::fs::write(&note, "a pinned row (`_seed: \"axil_first_v1\"`)\n").unwrap();
    let index = memory.join("MEMORY.md");
    let theirs = "- [Likes tabs](tabs.md) — always\n";
    let line = "- [Use axil proactively](feedback_axil_proactive.md) — store records\n";
    std::fs::write(&index, format!("{line}{theirs}")).unwrap();

    project.axil(&["sync"]);

    let rules = project.rules();
    assert_eq!(rules.len(), 1, "{rules:?}");
    let rule = rules[0]["data"]["rule"].as_str().unwrap();
    assert!(
        rule.starts_with("Axil has this project's decisions"),
        "{rule}"
    );
    let text = read(&claude_md);
    assert!(text.starts_with("# Ours\n\nUse tabs.\n\n"), "{text}");
    assert!(!text.contains("MANDATORY"), "{text}");
    assert!(!note.exists());
    assert_eq!(read(&index), theirs);

    // Nothing is left to do for a second one.
    project.axil(&["sync", "--claude-code"]);
    assert_eq!(read(&claude_md), text);
    assert_eq!(project.rules().len(), 1);
}

/// Every agent reads the pinned rule, not only Claude Code.
#[test]
fn sync_replaces_the_old_rule_for_other_agents_too() {
    let project = Project::new();
    project.axil(&["install", "--codex"]);
    project.rewrite_rule("Always consult Axil first. Before any repo-discovery run `axil boot`.");
    project.axil(&["sync", "--codex"]);
    let rule = &project.rules()[0]["data"]["rule"];
    assert!(rule.as_str().unwrap().starts_with("Axil has"), "{rule}");
}

#[test]
fn a_rule_the_user_has_rewritten_stays() {
    let project = Project::new();
    project.install();
    project.rewrite_rule("Ask Axil before you touch billing.");
    project.axil(&["sync", "--claude-code"]);
    let rules = project.rules();
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert_eq!(
        rules[0]["data"]["rule"],
        "Ask Axil before you touch billing."
    );
}
