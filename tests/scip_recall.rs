//! What an ingested SCIP index lets `recall-for-entity` and `recall-for-file`
//! find, through the `axil` binary: the memories about code this code really
//! uses, and not those about code that only happens to use `String` too.

#![cfg(feature = "cli")]
#![cfg(feature = "scip")]

use std::path::{Path, PathBuf};
use std::process::Command;

use axildb::{Axil, RecordId};
use axildb::graph::AxilBuilderGraphExt;
use axildb::scip::proto::{self, symbol_role};
use prost::Message;
use serde_json::{json, Value};

const HANDLE: &str = "rust-analyzer cargo app 0.1.0 api/handle().";
const LOGIN: &str = "rust-analyzer cargo app 0.1.0 auth/login().";
const CONFIG: &str = "rust-analyzer cargo app 0.1.0 config/Config#";
const EXPORT: &str = "rust-analyzer cargo app 0.1.0 report/export().";
const STRING: &str =
    "rust-analyzer cargo alloc https://github.com/rust-lang/rust/library/alloc string/String#";

/// `api::handle` calls `login` and takes a `Config`. `report::export` has
/// nothing to do with it, but both name `String` and have a first variable.
struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        Self::with(vec![
            doc("src/api.rs", HANDLE, &[LOGIN, CONFIG, STRING, "local 1"]),
            doc("src/auth.rs", LOGIN, &[]),
            doc("src/config.rs", CONFIG, &[]),
            doc("src/report.rs", EXPORT, &[STRING, "local 1"]),
        ])
    }

    fn with(documents: Vec<proto::Document>) -> Self {
        let project = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        drop(project.open());
        let index = proto::Index {
            documents,
            ..Default::default()
        };
        let scip = project.dir.path().join("index.scip");
        std::fs::write(&scip, index.encode_to_vec()).unwrap();
        project.axil(&["ingest-scip", scip.to_str().unwrap()]);
        project
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("memory.axil")
    }

    fn open(&self) -> Axil {
        Axil::open(self.db())
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap()
    }

    fn add_file_row(&self, row: Value) -> RecordId {
        self.open().insert("_idx_files", row).unwrap().id
    }

    /// Store a decision that mentions the entity of each symbol that has one.
    fn remember(&self, summary: &str, symbols: &[&str]) {
        let db = self.open();
        let record = db
            .insert("decisions", json!({ "summary": summary }))
            .unwrap();
        for entity in db.list("_entities").unwrap() {
            if symbols.iter().any(|s| entity.data["canonical_id"] == **s) {
                mention(&db, &record.id, &entity.id);
            }
        }
    }

    fn axil(&self, args: &[&str]) -> Value {
        self.axil_in("", args)
    }

    /// Run it in a directory of the project.
    fn axil_in(&self, dir: &str, args: &[&str]) -> Value {
        let home: &Path = self.dir.path();
        let out = Command::new(env!("CARGO_BIN_EXE_axil"))
            .current_dir(home.join(dir))
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("AXIL_DAEMON", "off")
            .env_remove("AXIL_DB")
            .env_remove("CLAUDE_PROJECT_DIR")
            .arg("--db")
            .arg(self.db())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "axil {args:?}: {out:?}");
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("axil {args:?} printed no JSON ({e}): {out:?}"))
    }

    /// The summaries a recall command returns, in its order.
    fn recalled_in_order(&self, args: &[&str]) -> Vec<String> {
        summaries(&self.axil(args))
    }

    /// The same, sorted.
    fn recalled(&self, args: &[&str]) -> Vec<String> {
        let mut found = self.recalled_in_order(args);
        found.sort();
        found
    }
}

fn summaries(out: &Value) -> Vec<String> {
    out["results"]
        .as_array()
        .unwrap_or_else(|| panic!("no results array: {out}"))
        .iter()
        .map(|r| r["summary"].as_str().unwrap().to_string())
        .collect()
}

fn mention(db: &Axil, record: &RecordId, entity: &RecordId) {
    db.relate(record, "mentions", entity, None).unwrap();
}

/// A file that defines `symbol`, with a body that names each of `uses`.
fn doc(path: &str, symbol: &str, uses: &[&str]) -> proto::Document {
    doc_of(path, &[(symbol, uses)])
}

/// A file with several definitions, one after the other.
fn doc_of(path: &str, definitions: &[(&str, &[&str])]) -> proto::Document {
    let definition = |symbol: &str, line: i32, end: i32| proto::Occurrence {
        range: vec![line, 4, 10],
        symbol: symbol.into(),
        symbol_roles: symbol_role::DEFINITION,
        enclosing_range: vec![line, 0, end, 0],
        ..Default::default()
    };
    let mut occurrences = Vec::new();
    for (start, (symbol, uses)) in (0..).step_by(100).zip(definitions) {
        occurrences.push(definition(symbol, start + 1, start + 50));
        for (line, used) in (start + 10..).zip(*uses) {
            if used.starts_with("local ") {
                occurrences.push(definition(used, line, line));
            }
            occurrences.push(proto::Occurrence {
                range: vec![line, 20, 30],
                symbol: (*used).into(),
                symbol_roles: symbol_role::READ_ACCESS,
                ..Default::default()
            });
        }
    }
    proto::Document {
        language: "Rust".into(),
        relative_path: path.into(),
        occurrences,
        ..Default::default()
    }
}

#[test]
fn recall_follows_what_the_code_uses_and_not_what_everything_uses() {
    let project = Project::new();
    project.remember("tokens expire after an hour", &[LOGIN]);
    project.remember("read the port once at startup", &[CONFIG]);
    project.remember("write rows in batches", &[EXPORT]);
    // What an agent stores about a type everybody uses, or an older ingest's
    // local variable, says nothing about this function.
    project.remember("prefer borrowed text", &[STRING, "local 1"]);

    let used = [
        "read the port once at startup",
        "tokens expire after an hour",
    ];
    assert_eq!(
        project.recalled(&["recall-for-entity", HANDLE, "--depth", "3"]),
        used
    );
    assert_eq!(project.recalled(&["recall-for-file", "src/api.rs"]), used);
    // And the other way: nothing leads from the export to the handler.
    assert_eq!(
        project.recalled(&["recall-for-file", "src/report.rs"]),
        ["write rows in batches"]
    );
    // What uses the type: a reference is followed back to the code it is in.
    assert_eq!(
        project.recalled(&["recall-for-entity", CONFIG, "--depth", "2"]),
        used
    );
}

fn function(name: &str) -> String {
    format!("rust-analyzer cargo app 0.1.0 {name}().")
}

#[test]
fn the_nearest_memories_come_first() {
    // `a` calls `b1`..`b4`, each of those the `c` of its number, and that the `d`.
    let names = |of: &str| [1, 2, 3, 4].map(|n| function(&format!("{of}{n}")));
    let (a, b, c, d) = (function("a"), names("b"), names("c"), names("d"));
    let mut documents = vec![doc("src/a.rs", &a, &b.each_ref().map(String::as_str))];
    for n in 0..4 {
        documents.push(doc(&format!("src/b{n}.rs"), &b[n], &[&c[n]]));
        documents.push(doc(&format!("src/c{n}.rs"), &c[n], &[&d[n]]));
        documents.push(doc(&format!("src/d{n}.rs"), &d[n], &[]));
    }
    let project = Project::with(documents);
    for n in 0..4 {
        project.remember(&format!("farther {n}"), &[&d[n]]);
        project.remember(&format!("far {n}"), &[&c[n]]);
        project.remember(&format!("near {n}"), &[&b[n]]);
    }
    project.remember("here", &[&a]);

    let walk = ["recall-for-entity", &a, "--depth", "3", "--top-k"];
    let of = |top_k| project.recalled_in_order(&[&walk[..], &[top_k]].concat());
    let all = of("20");
    let distance: Vec<&str> = all.iter().map(|s| s.split(' ').next().unwrap()).collect();
    let by_distance = [("here", 1), ("near", 4), ("far", 4), ("farther", 4)];
    let nearest_first = by_distance.map(|(name, times)| vec![name; times]).concat();
    assert_eq!(distance, nearest_first);
    assert_eq!(of("5"), all[..5]);
    assert_eq!(of("9"), all[..9]);
    let trace = ["recall-for-entity", &a, "--depth", "2", "--trace-graph"];
    let trace = project.axil(&trace)["trace"].clone();
    let depths: Vec<u64> = trace
        .as_array()
        .unwrap()
        .iter()
        .map(|hop| hop["depth"].as_u64().unwrap())
        .collect();
    assert_eq!(depths, [0, 1, 1, 1, 1, 2, 2, 2, 2]);
    assert_eq!(trace[0]["via"], "seed");
    let trace = [
        "recall-for-entity",
        &a,
        "--trace-graph",
        "--edge-types",
        "defined_in",
    ];
    let trace = project.axil(&trace)["trace"].clone();
    let layers = [&trace[0]["layer"], &trace[1]["layer"]];
    assert_eq!(layers, ["_entities", "_idx_files"]);
    assert!(of("0").is_empty());

    // What the file itself defines comes before what that calls.
    let of_file = project.recalled_in_order(&["recall-for-file", "src/a.rs"]);
    assert_eq!(of_file[0], "here");
    assert!(of_file[1..].iter().all(|s| s.starts_with("near")));
    assert_eq!(of_file.len(), 5);
    let two = project.recalled_in_order(&["recall-for-file", "src/a.rs", "--top-k", "2"]);
    assert_eq!(two, of_file[..2]);
}

#[test]
fn what_everything_calls_connects_nothing() {
    let unwrap = "rust-analyzer cargo core 1.0 option/Option#unwrap().";
    let (parse, print) = (function("parse"), function("print"));
    let project = Project::with(vec![
        doc("src/parse.rs", &parse, &[unwrap]),
        doc("src/print.rs", &print, &[unwrap]),
    ]);
    project.remember("tabs count as one", &[&parse]);
    project.remember("wrap at eighty", &[&print]);
    project.remember("panics are fine in tests", &[unwrap]);

    // The walk gets to `unwrap`, but not from there to whoever calls it.
    assert_eq!(
        project.recalled(&["recall-for-entity", &parse, "--depth", "3"]),
        ["panics are fine in tests", "tabs count as one"]
    );
    // Unless that is the question.
    assert_eq!(project.recalled(&["recall-for-entity", unwrap]).len(), 3);
}

/// Every test file and example of a package is a crate of its own, but the
/// index names all of their symbols after the package. So a helper that two
/// test files each have for themselves is one symbol.
#[test]
fn a_name_that_several_files_define_connects_nothing() {
    let names = ["temp_db", "checks_login", "checks_export", "open", "seed"];
    let [temp_db, checks_login, checks_export, open, seed] = names.map(function);
    let project = Project::with(vec![
        doc_of(
            "tests/login.rs",
            &[(&temp_db, &[&open]), (&checks_login, &[&temp_db, LOGIN])],
        ),
        doc_of(
            "tests/export.rs",
            &[(&temp_db, &[&seed]), (&checks_export, &[&temp_db, EXPORT])],
        ),
        doc("src/open.rs", &open, &[]),
        doc("src/seed.rs", &seed, &[]),
        doc("src/auth.rs", LOGIN, &[]),
        doc("src/report.rs", EXPORT, &[]),
    ]);
    project.remember("about a temp_db", &[&temp_db]);
    project.remember("about checks_login", &[&checks_login]);
    project.remember("about checks_export", &[&checks_export]);
    project.remember("about open", &[&open]);
    project.remember("about seed", &[&seed]);
    project.remember("about login", &[LOGIN]);
    project.remember("about export", &[EXPORT]);

    // Which `temp_db` calls `seed`, and which one the memory is about, the
    // index can't tell.
    assert_eq!(
        project.recalled(&["recall-for-file", "tests/login.rs"]),
        ["about checks_login", "about login"]
    );
    assert_eq!(
        project.recalled(&["recall-for-file", "tests/export.rs"]),
        ["about checks_export", "about export"]
    );
    // Something calls `seed`, but no telling what it has to do with this file.
    assert_eq!(
        project.recalled(&["recall-for-file", "src/seed.rs"]),
        ["about seed"]
    );
    // A walk gets to the name, and no further.
    assert_eq!(
        project.recalled(&["recall-for-entity", &checks_login, "--depth", "3"]),
        ["about a temp_db", "about checks_login", "about login"]
    );
    // Nor from there to the other files, coming from the one that both are in.
    let through_files = [
        "recall-for-entity",
        &checks_login,
        "--depth",
        "4",
        "--edge-types",
        "defined_in",
    ];
    assert_eq!(
        project.recalled(&through_files),
        ["about a temp_db", "about checks_login"]
    );
    // Whoever asks for the name gets what there is on all that have it.
    assert_eq!(
        project.recalled(&["recall-for-entity", &temp_db, "--depth", "1"]),
        [
            "about a temp_db",
            "about checks_export",
            "about checks_login",
            "about open",
            "about seed",
        ]
    );
}

#[test]
fn a_file_is_not_mistaken_for_one_with_the_same_name() {
    let [api, user, web] = ["api", "user", "web"].map(function);
    let project = Project::with(vec![
        doc("src/api/mod.rs", &api, &[]),
        doc("src/user/mod.rs", &user, &[]),
        doc("web/src/page.rs", &web, &[]),
    ]);
    project.remember("version the routes", &[&api]);
    project.remember("names are unique", &[&user]);
    project.remember("render on the server", &[&web]);
    let of = |file: &str| project.recalled(&["recall-for-file", file]);
    assert_eq!(of("src/user/mod.rs"), ["names are unique"]);
    assert_eq!(of("src\\user\\mod.rs"), ["names are unique"]);
    let absolute = project.dir.path().join("src/api/mod.rs");
    assert_eq!(of(absolute.to_str().unwrap()), ["version the routes"]);
    if cfg!(windows) {
        assert_eq!(of("SRC\\User\\Mod.rs"), ["names are unique"]);
    }
    // From an agent that was started in `web`.
    assert_eq!(of("src/page.rs"), ["render on the server"]);
    // About to be made: with its whole path it can't be the one in `web`.
    let new = project.dir.path().join("src/page.rs");
    assert!(of(new.to_str().unwrap()).is_empty());
    // One of two, and one that ends like another's name.
    assert!(of("mod.rs").is_empty());
    assert!(of("age.rs").is_empty());
    // A new file, which is not the one in `web`.
    std::fs::create_dir_all(project.dir.path().join("src")).unwrap();
    std::fs::write(project.dir.path().join("src/page.rs"), "").unwrap();
    assert!(of("src/page.rs").is_empty());
}

/// An agent that was started further down names files from there.
#[test]
fn a_file_is_also_looked_for_from_the_working_directory() {
    let [admin, web, draft] = ["admin", "web", "draft"].map(function);
    let project = Project::with(vec![
        doc("admin/src/page.rs", &admin, &[]),
        doc("web/src/page.rs", &web, &[]),
        doc("admin/src/draft.rs", &draft, &[]),
    ]);
    project.remember("only admins see it", &[&admin]);
    project.remember("render on the server", &[&web]);
    project.remember("drafts are private", &[&draft]);
    let in_web = |file: &str| summaries(&project.axil_in("web", &["recall-for-file", file]));
    std::fs::create_dir_all(project.dir.path().join("web/src")).unwrap();
    // From the root it could be either of two.
    assert!(project
        .recalled(&["recall-for-file", "src/page.rs"])
        .is_empty());
    assert_eq!(in_web("src/page.rs"), ["render on the server"]);
    assert_eq!(in_web("../admin/src/page.rs"), ["only admins see it"]);
    assert_eq!(in_web("./src/page.rs"), ["render on the server"]);
    // The only one there is, until `web` has its own, which is not indexed.
    assert_eq!(in_web("src/draft.rs"), ["drafts are private"]);
    std::fs::write(project.dir.path().join("web/src/draft.rs"), "").unwrap();
    assert!(in_web("src/draft.rs").is_empty());
}

/// SCIP makes a row for a file that was not indexed yet, and in a database of
/// an older version the indexer has made one of its own since.
#[test]
fn a_file_with_two_rows_has_what_either_knows() {
    let project = Project::new();
    project.remember("lock after five tries", &[LOGIN]);
    let case = if cfg!(windows) {
        "SRC/Auth.rs"
    } else {
        "src/auth.rs"
    };
    let row = project.add_file_row(json!({ "path": case, "summary": "Checks who it is" }));
    // As an older version stored it on Windows.
    project.add_file_row(json!({ "path": "tools\\gen.rs", "summary": "Makes the tables" }));
    // A later ingest that only adds has linked the symbols to these too. They
    // are not other files.
    let second = project.add_file_row(json!({ "path": "src\\api.rs" }));
    {
        let db = project.open();
        let entities = db.list("_entities").unwrap();
        for (symbol, row) in [(LOGIN, &row), (HANDLE, &second)] {
            let entity = entities.iter().find(|e| e.data["canonical_id"] == symbol);
            db.relate(&entity.unwrap().id, "defined_in", row, None)
                .unwrap();
        }
    }
    let through_handle = ["recall-for-entity", CONFIG, "--depth", "2"];
    let lookups = [&["recall-for-file", "src/api.rs"][..], &through_handle];
    let found = lookups.map(|lookup| project.recalled(lookup));
    assert_eq!(found, [["lock after five tries"]; 2]);

    for file in [
        "src/auth.rs",
        "auth.rs",
        "src//auth.rs",
        "tools/../src/auth.rs",
    ] {
        let mut found = project.recalled(&["recall-for-file", file]);
        if cfg!(feature = "indexer") {
            assert_eq!(found.remove(0), "Checks who it is", "{file}");
        }
        assert_eq!(found, ["lock after five tries"], "{file}");
    }
    if cfg!(feature = "indexer") {
        for file in ["tools/gen.rs", "tools\\gen.rs", "gen.rs"] {
            let found = project.recalled(&["recall-for-file", file]);
            assert_eq!(found, ["Makes the tables"], "{file}");
        }
    }
}

/// What depends on a file is asked for the same file as everything else.
#[cfg(feature = "indexer")]
#[test]
fn impact_is_that_of_the_very_file() {
    let project = Project::new();
    project.add_file_row(json!({ "path": "src/api/mod.rs", "_scip_stub": true }));
    let [api, user, app] = ["api", "user", "app"].map(|name| {
        let file = project.add_file_row(json!({ "path": format!("src/{name}/mod.rs") }));
        let db = project.open();
        let module = db.insert("_idx_modules", json!({ "name": name })).unwrap();
        db.relate(&module.id, "contains", &file, None).unwrap();
        module.id
    });
    let db = project.open();
    db.relate(&app, "depends_on", &api, None).unwrap();
    db.relate(&api, "depends_on", &user, None).unwrap();
    drop(db);
    let dependents = |file: &str| {
        let out = project.axil(&["recall-for-file", file]);
        let results = out["results"].as_array().unwrap().clone();
        let mut impact = results
            .into_iter()
            .filter(|r| r["match"] == "impact_analysis");
        impact.next().map(|r| r["direct_dependents"].clone())
    };
    assert_eq!(
        dependents("src/api/mod.rs"),
        Some(json!(["src/app/mod.rs"]))
    );
    let absolute = project.dir.path().join("src/user/mod.rs");
    let absolute = absolute.to_str().unwrap();
    assert_eq!(dependents(absolute), Some(json!(["src/api/mod.rs"])));
    // Any of the three.
    assert_eq!(dependents("mod.rs"), None);
}

/// `..` after a link leads to where the link points, not back to its place.
#[cfg(unix)]
#[test]
fn a_path_through_a_link_is_the_file_it_leads_to() {
    let [here, below] = ["here", "below"].map(function);
    let project = Project::with(vec![doc("x.rs", &here, &[]), doc("sub/x.rs", &below, &[])]);
    project.remember("the one in the root", &[&here]);
    project.remember("the one in sub", &[&below]);
    let root = project.dir.path();
    std::fs::create_dir_all(root.join("sub/dir")).unwrap();
    for file in ["x.rs", "sub/x.rs"] {
        std::fs::write(root.join(file), "").unwrap();
    }
    std::os::unix::fs::symlink(root.join("sub/dir"), root.join("link")).unwrap();
    let of = |file: &str| project.recalled(&["recall-for-file", file]);
    assert_eq!(of("link/../x.rs"), ["the one in sub"]);
    assert_eq!(of("sub/../x.rs"), ["the one in the root"]);
}

/// What an agent stores only has the name of a function in its text.
#[test]
fn a_memory_is_found_by_the_code_it_names() {
    const CHECK: &str = "rust-analyzer cargo app 0.1.0 auth/check_login().";
    let documents = || {
        vec![
            doc("src/api.rs", HANDLE, &[CHECK]),
            doc("src/auth.rs", CHECK, &[]),
        ]
    };
    let project = Project::with(documents());
    let store = |table: &str, data: Value| {
        project.axil(&["store", table, &data.to_string()]);
    };
    store("commits", json!({"summary": "Split `check_login` in two"}));
    store(
        "decisions",
        json!({"summary": "`check_login` never blocks"}),
    );
    store("context", json!({"summary": "The login page is slow"}));
    // The hook's own note on a search that found nothing.
    store(
        "context",
        json!({"summary": "Fallback capture for query: check_login", "_origin": "fallback_capture"}),
    );
    // No longer true, one way or the other.
    store(
        "decisions",
        json!({"summary": "`check_login` blocks", "_superseded": true}),
    );
    store(
        "context",
        json!({"summary": "`check_login` is off", "valid_until": "2020-01-01T00:00:00Z"}),
    );
    let known = ["`check_login` never blocks", "Split `check_login` in two"];
    let by_name = ["recall-for-entity", "check_login"];

    // Asked for by the very name, without another ingest.
    assert_eq!(project.recalled_in_order(&by_name), known);
    // From its file, or its caller, there is no way before that.
    let of_file = ["recall-for-file", "src/auth.rs"];
    assert!(project.recalled(&of_file).is_empty());

    let index = proto::Index {
        documents: documents(),
        ..Default::default()
    };
    let scip = project.dir.path().join("index.scip");
    std::fs::write(&scip, index.encode_to_vec()).unwrap();
    let report = project.axil(&["ingest-scip", scip.to_str().unwrap()]);
    assert_eq!(report["names_linked"], 1);
    assert_eq!(project.recalled_in_order(&by_name), known);
    assert_eq!(project.recalled_in_order(&of_file), known);
    assert_eq!(
        project.recalled_in_order(&["recall-for-entity", HANDLE]),
        known
    );

    // One that comes after the ingest waits for the next upkeep, not for the
    // next index.
    store("errors", json!({"error": "`auth::check_login` hung"}));
    let has_it = || {
        project
            .recalled(&of_file)
            .contains(&"`auth::check_login` hung".to_string())
    };
    assert!(!has_it());
    let done = project.axil(&["maintain", "--if-stale"]);
    let ran = done["ran"].as_array().unwrap();
    assert!(ran.contains(&json!("name_links")), "{done}");
    assert!(has_it());
}

#[test]
fn a_name_that_several_symbols_have_comes_with_the_others() {
    let symbol = |name: &str| format!("rust-analyzer cargo app 0.1.0 {name}");
    let [store, cache, field] = [
        "db/impl#[Store]insert().",
        "mem/impl#[Cache]insert().",
        "cli/Command#insert.",
    ]
    .map(symbol);
    let mut cli = doc("src/cli.rs", &field, &[]);
    cli.symbols.push(proto::SymbolInformation {
        symbol: field.clone(),
        display_name: "insert".into(),
        ..Default::default()
    });
    let project = Project::with(vec![
        cli,
        doc("src/mem.rs", &cache, &[]),
        doc("src/db.rs", &store, &[]),
        doc("src/api.rs", HANDLE, &[&store]),
    ]);
    project.remember("rows go in one by one", &[&store]);
    project.remember("the cache evicts first", &[&cache]);

    // The method that is called, not the first that was stored.
    let found = project.axil(&["recall-for-entity", "insert"]);
    assert_eq!(found["canonical_id"], store);
    assert_eq!(summaries(&found), ["rows go in one by one"]);
    let others = json!([{ "canonical_id": cache, "file": "src/mem.rs" }]);
    assert_eq!(found["candidates"], others);

    let found = project.axil(&["recall-for-entity", "Cache::insert"]);
    assert_eq!(found["canonical_id"], cache);
    assert_eq!(summaries(&found), ["the cache evicts first"]);
    assert!(found.get("candidates").is_none());

    let resolved = project.axil(&["entity-resolve-scoped", "insert"]);
    assert_eq!(resolved["canonical_id"], store);
    assert_eq!(resolved["candidates"], others);
    // A scope says which.
    let scoped = [
        "entity-resolve-scoped",
        "insert",
        "--scope",
        "file:src/cli.rs",
    ];
    assert_eq!(project.axil(&scoped)["canonical_id"], field);
}

/// Only a refresh knows that every project was ingested, so only it removes
/// what older versions left without saying of which project it is.
#[test]
fn an_ingest_says_that_leftovers_need_a_refresh() {
    let project = Project::new();
    let scip = project.dir.path().join("index.scip");
    let warning = || {
        let out = Command::new(env!("CARGO_BIN_EXE_axil"))
            .current_dir(project.dir.path())
            .env("AXIL_DAEMON", "off")
            .arg("--db")
            .arg(project.db())
            .args(["ingest-scip", scip.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    assert!(!warning().contains("scip refresh"));

    let db = project.open();
    let old = ["a", "b"].map(|name| {
        let symbol = format!("rust-analyzer cargo gone 0.1.0 {name}().");
        let row = json!({ "canonical_id": symbol, "name": name, "source_text": "scip" });
        db.insert("_entities", row).unwrap().id
    });
    let of_an_older_version = json!({ "confidence": "heuristic", "scip_grounded": true });
    db.relate(&old[0], "calls", &old[1], Some(of_an_older_version))
        .unwrap();
    drop(db);
    let warning = warning();
    assert!(warning.contains("1 edges"), "{warning}");
    assert!(warning.contains("`axil scip refresh`"), "{warning}");
}
