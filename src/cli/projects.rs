//! `axil projects`, the map of the projects on this computer, and
//! `--project`, which asks the database of another one.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use axildb::projects::{self, Joined, Project, ProjectError, ProjectMap};
use clap::Subcommand;
use serde_json::json;

use crate::{Cli, Command, Output, EXIT_OK};

/// What to do with the map; without one of these, `axil projects` shows it.
#[derive(Subcommand)]
pub enum ProjectsOp {
    /// Keep a project off the map, so that no other project finds it.
    Hide {
        /// Its name or folder [default: the project here].
        // Not `project`: `--project` has that name in every command.
        name: Option<String>,
    },
    /// Put a hidden project back on the map.
    Share {
        /// Its folder [default: the project here].
        folder: Option<PathBuf>,
    },
    /// Take a project off the map until it is next at work, for one that was
    /// moved or deleted.
    Forget {
        /// Its name or folder.
        name: String,
    },
}

/// Run `axil projects`.
pub fn handle(op: Option<ProjectsOp>, json: bool, out: &Output) -> Result<i32> {
    match op {
        None => list(json, out)?,
        Some(ProjectsOp::Hide { name }) => {
            let root = match name {
                Some(name) => match ProjectMap::load()?.find(&name) {
                    Ok(found) => PathBuf::from(&found.root),
                    // One that isn't on the map yet.
                    Err(ProjectError::Unknown { .. })
                        if Path::new(&name).join(".axil").is_dir() =>
                    {
                        std::path::absolute(&name)?
                    }
                    Err(e) => return Err(e.into()),
                },
                None => root_here()?,
            };
            projects::set_private(&root, true)?;
            out.print(&json!({"ok": true, "hidden": shown(&root)}));
        }
        Some(ProjectsOp::Share { folder }) => {
            let root = match folder {
                Some(folder) => folder,
                None => root_here()?,
            };
            match projects::set_private(&root, false)? {
                Joined::Yes => out.print(&json!({"ok": true, "shared": shown(&root)})),
                _ => anyhow::bail!(
                    "{} can't be on the map: it has no Axil database (`axil install` makes one), \
                     or it is a temporary folder or a second working copy of a project",
                    shown(&root)
                ),
            }
        }
        Some(ProjectsOp::Forget { name }) => {
            let root = projects::forget(&name)?;
            out.print(&json!({"ok": true, "forgotten": root}));
        }
    }
    Ok(EXIT_OK)
}

/// Put the project at `root` on the map. Nothing fails for want of the map.
pub fn join(root: &Path) -> Option<Joined> {
    // Tests run debug builds, and their projects aren't real.
    if cfg!(debug_assertions) && std::env::var_os(projects::PROJECTS_ENV).is_none() {
        return None;
    }
    projects::join(root).ok()
}

/// How to ask the other projects that `prompt`, typed in the project at
/// `here`, speaks of: a line for each, and the id it is remembered by. None
/// for those whose id is in `seen`.
pub fn named_in(prompt: &str, here: &Path, seen: &HashSet<String>) -> Vec<(String, String)> {
    /// A prompt that names more is about the projects as such.
    const MOST: usize = 2;
    let Ok(map) = ProjectMap::load() else {
        return Vec::new();
    };
    // The prompt waits for this, and a drive on the network that isn't
    // connected can take half a minute to say so. Whether a project there is
    // private is looked at when it is asked.
    let is_far = |project: &Project| project.root.starts_with("//");
    let named = map.named_in(prompt, here).into_iter();
    named
        .map(|project| (format!("project:{}", project.root), project))
        .filter(|(id, _)| !seen.contains(id))
        .filter(|(_, project)| is_far(project) || (project.is_there() && !project.is_private()))
        .take(MOST)
        .map(|(id, project)| (id, hint(&map, project)))
        .collect()
}

/// The name of a project as one argument on a command line.
pub fn as_argument(name: &str) -> String {
    match name.contains(' ') {
        true => format!("\"{name}\""),
        false => name.to_string(),
    }
}

fn hint(map: &ProjectMap, project: &Project) -> String {
    let asked = as_argument(map.asked_by(project));
    format!(
        "[axil] The project {} is in {} and has an index and a memory of its own. Ask it from here: \
         axil code-search \"<name or words>\" --project {asked}, axil recall \"<question>\" --project {asked}",
        project.name, project.root
    )
}

fn list(json: bool, out: &Output) -> Result<()> {
    let mut map = ProjectMap::load()?;
    map.projects.retain(|project| !project.is_private());
    if json {
        let all: Vec<_> = map
            .projects
            .iter()
            .map(|project| {
                let mut row = json!(project);
                row["there"] = json!(project.is_there());
                row
            })
            .collect();
        out.print(&json!({ "projects": all }));
        return Ok(());
    }
    if map.projects.is_empty() {
        outln!("(no projects yet: one gets here at `axil install`, or when an AI session starts in it)");
        return Ok(());
    }
    for project in &map.projects {
        outln!("{}", line(project));
    }
    outln!("Ask one: axil recall \"<question>\" --project <name>, axil code-search \"<words>\" --project <name>");
    Ok(())
}

/// A project as one line: name, package, language, folder, what it is.
fn line(project: &Project) -> String {
    let mut line = project.name.clone();
    if let Some(package) = &project.package {
        line.push_str(&format!(" ({package})"));
    }
    if let Some(language) = &project.language {
        line.push_str(&format!(" · {language}"));
    }
    line.push_str(&format!(" · {}", project.root));
    if !project.is_there() {
        line.push_str(" (not there now)");
    }
    if let Some(about) = &project.about {
        line.push_str(&format!(" · {about}"));
    }
    line
}

/// The folder of the project that this process runs in.
fn root_here() -> Result<PathBuf> {
    crate::find_axil_dir_from(std::env::current_dir()?)
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .context("no Axil database here or in a folder above; give the project's name or folder")
}

fn shown(root: &Path) -> String {
    root.to_string_lossy().replace('\\', "/")
}

/// With `--project`, point `cli` at that project's database, and tell its
/// folder on stderr: the paths in the answer are relative to it. `cli.project`
/// stays set, which makes the command leave out what the other project keeps to
/// itself (see [`projects::keeps_to_itself`]).
pub fn enter(cli: &mut Cli) -> Result<()> {
    let Some(name) = &cli.project else {
        return Ok(());
    };
    if !can_ask_another(&cli.command) {
        anyhow::bail!(
            "--project works with recall, code-search, recall-for-file, fts and get. \
             For anything else, run axil in that project's folder (`axil projects` lists them)"
        );
    }
    let map = ProjectMap::load()?;
    let project = map.find(name)?;
    if !cli.quiet {
        errln!("[axil] project {} in {}", project.name, project.root);
    }
    cli.db = Some(project.db());
    Ok(())
}

/// The other project that `cli` asks, once [`enter`] has found it: the name it
/// was asked for by, and its folder.
pub fn asked(cli: &Cli) -> Option<(String, String)> {
    let root = cli.db.as_deref()?.parent()?.parent()?;
    Some((cli.project.clone()?, shown(root)))
}

/// Whether `command` only looks something up, and leaves out the records that
/// a project keeps to itself.
pub fn can_ask_another(command: &Command) -> bool {
    match command {
        #[cfg(feature = "embed")]
        Command::Recall { .. } => true,
        #[cfg(feature = "indexer")]
        Command::CodeSearch { .. } => true,
        #[cfg(feature = "fts")]
        Command::Fts { .. } => true,
        Command::RecallForFile { .. } | Command::Get { .. } => true,
        _ => false,
    }
}

/// `argv` for a daemon to run on `db`, the database that [`enter`] found for
/// its `--project`.
#[cfg_attr(not(unix), allow(dead_code))] // the daemon is for Unix only
pub fn argv_on(argv: Vec<String>, db: &Path) -> Option<Vec<String>> {
    let mut rest = argv.into_iter();
    let mut on = vec![rest.next()?, "--db".into(), db.to_str()?.into()];
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            // The project's database is meant, whatever was given.
            "--db" => drop(rest.next()),
            "--" => {
                on.push(arg);
                on.extend(rest);
                break;
            }
            other if other.starts_with("--db=") => {}
            _ => on.push(arg),
        }
    }
    Some(on)
}

/// What to use now instead of `command`, one of those that the map of the
/// projects took the place of.
pub fn instead_of(command: &str) -> Option<&'static str> {
    match command {
        "workspace" => Some(
            "`axil workspace` is gone: a project gets on the map of this computer's projects \
             by itself. `axil projects` shows them, and `--project <name>` asks one \
             (axil recall \"<question>\" --project <name>)",
        ),
        "recall-across" => Some(
            "`axil recall-across` is gone: ask one project with \
             axil recall \"<question>\" --project <name>. `axil projects` lists the names",
        ),
        "bridge" => Some(
            "`axil bridge` is gone: projects are no longer linked record by record. \
             `axil projects` lists them, and `--project <name>` asks one",
        ),
        "consent" => Some(
            "`axil consent` is gone: `axil projects hide` keeps a whole project to itself. \
             A record that was set to private stays private",
        ),
        "trace-record" => {
            Some("`axil trace-record` is gone. In the record's project, `axil get <id>` shows it")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(args: &[&str]) -> Vec<String> {
        let argv = args.iter().map(|arg| arg.to_string()).collect();
        argv_on(argv, Path::new("/w/api/.axil/memory.axil")).unwrap()
    }

    #[test]
    fn a_daemon_gets_the_database_that_was_found() {
        let want = |rest: &[&str]| {
            let mut all = vec!["axil", "--db", "/w/api/.axil/memory.axil"];
            all.extend(rest);
            all.into_iter().map(String::from).collect::<Vec<_>>()
        };
        assert_eq!(
            on(&["axil", "recall", "how", "--project", "api"]),
            want(&["recall", "how", "--project", "api"])
        );
        assert_eq!(
            on(&["axil", "--db", "x.axil", "fts", "--project=api", "a"]),
            want(&["fts", "--project=api", "a"])
        );
        assert_eq!(
            on(&["axil", "--project", "api", "--db=x", "fts", "--", "--db"]),
            want(&["--project", "api", "fts", "--", "--db"])
        );
    }

    #[test]
    fn a_hint_says_how_to_ask() {
        let map: ProjectMap = toml::from_str(
            r#"
            [[project]]
            name = "my shop"
            root = "/nowhere/my shop"
            last_seen = "2026-12-30"
            "#,
        )
        .unwrap();
        let line = hint(&map, &map.projects[0]);
        assert!(line.contains("is in /nowhere/my shop and"), "{line}");
        assert!(line.ends_with("--project \"my shop\""), "{line}");
        // Of two with one name, only the folder says which.
        let mut two = map.clone();
        two.projects.push(map.projects[0].clone());
        two.projects[1].root = "/elsewhere/my shop".into();
        let line = hint(&two, &two.projects[1]);
        assert!(line.ends_with("--project \"/elsewhere/my shop\""), "{line}");
    }

    #[test]
    fn a_project_is_one_line() {
        let map: ProjectMap = toml::from_str(
            r#"
            [[project]]
            name = "api"
            package = "@acme/payments"
            root = "/nowhere/api"
            language = "typescript"
            about = "Takes the money"
            last_seen = "2026-12-30"
            [[project]]
            name = "notes"
            root = "/nowhere/notes"
            last_seen = "2026-12-30"
            "#,
        )
        .unwrap();
        let lines: Vec<String> = map.projects.iter().map(line).collect();
        assert_eq!(
            lines,
            [
                "api (@acme/payments) · typescript · /nowhere/api (not there now) · Takes the money",
                "notes · /nowhere/notes (not there now)"
            ]
        );
    }
}
