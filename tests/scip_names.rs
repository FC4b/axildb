//! Which symbol a name in a memory is linked to, and that the link follows
//! the code.

#![cfg(feature = "scip")]

use std::path::PathBuf;

use axildb::{Axil, RecordId};
use axildb::graph::AxilBuilderGraphExt;
use axildb::scip::proto::{self, symbol_role};
use axildb::scip::{ingest_scip, link_names, NameLinks, SymbolNames, EDGE_NAMES};
use prost::Message;
use serde_json::json;

/// A database, and what an index says of the project it is for.
struct Repo {
    db: Axil,
    dir: tempfile::TempDir,
}

impl Repo {
    /// Each file with the symbols it defines, all of the crate `app`. After a
    /// `->` come those the symbol before it uses.
    fn new(files: &[(&str, &[&str])]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("t.axil"))
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap();
        let repo = Self { db, dir };
        repo.ingest(files);
        repo
    }

    fn ingest(&self, files: &[(&str, &[&str])]) -> usize {
        let documents = files.iter().map(|(path, symbols)| {
            let mut occurrences = Vec::new();
            let mut described = Vec::new();
            for (line, symbol) in symbols.iter().enumerate() {
                let line = 10 * line as i32;
                let mut names = symbol.split("->").map(|name| match name.contains(' ') {
                    true => name.to_string(),
                    false => format!("rust-analyzer cargo app 0.1.0 {name}"),
                });
                let defined = names.next().unwrap();
                described.push(proto::SymbolInformation {
                    symbol: defined.clone(),
                    ..Default::default()
                });
                occurrences.push(proto::Occurrence {
                    range: vec![line, 4, 10],
                    enclosing_range: vec![line, 0, line + 9, 0],
                    symbol: defined,
                    symbol_roles: symbol_role::DEFINITION,
                    ..Default::default()
                });
                occurrences.extend(names.map(|symbol| proto::Occurrence {
                    range: vec![line + 1, 4, 10],
                    symbol,
                    ..Default::default()
                }));
            }
            proto::Document {
                language: "Rust".into(),
                relative_path: path.to_string(),
                occurrences,
                symbols: described,
                ..Default::default()
            }
        });
        let index = proto::Index {
            documents: documents.collect(),
            ..Default::default()
        };
        let path: PathBuf = self.dir.path().join("index.scip");
        std::fs::write(&path, index.encode_to_vec()).unwrap();
        ingest_scip(&self.db, &path).unwrap().names_linked
    }

    /// Store a memory, as `axil store` does.
    fn remember(&self, text: &str) -> RecordId {
        let memory = self.db.insert("decisions", json!({ "summary": text }));
        let id = memory.unwrap().id;
        self.db.auto_link(&id, None).unwrap();
        id
    }

    /// What the names in this memory are linked to, without the crate.
    fn meant_in(&self, memory: &RecordId) -> Vec<String> {
        let graph = self.db.graph_index_ref().unwrap();
        let out = axildb::Direction::Out;
        let names = graph.neighbors(memory.clone(), Some("mentions"), out);
        let symbols = names
            .unwrap()
            .into_iter()
            .flat_map(|name| graph.neighbors(name, Some(EDGE_NAMES), out).unwrap());
        let mut symbols: Vec<String> = symbols
            .map(|id| {
                let row = self.db.get(&id).unwrap().unwrap();
                let symbol = row.data["canonical_id"].as_str().unwrap();
                symbol.rsplit(' ').next().unwrap().to_string()
            })
            .collect();
        symbols.sort();
        // `Store::recall()` is found as a call and as code: two names.
        symbols.dedup();
        symbols
    }

    fn likeliest(&self, name: &str) -> Vec<String> {
        let rows = self.db.list("_entities").unwrap();
        let found = SymbolNames::new(&rows).matching(&self.db, name);
        let last = |symbol: String| symbol.rsplit(' ').next().unwrap().to_string();
        found.into_iter().map(|m| last(m.canonical_id)).collect()
    }

    fn edges(&self) -> Vec<(String, String)> {
        let mut edges = Vec::new();
        let graph = self.db.graph_index_ref().unwrap();
        graph
            .for_each_edge(&mut |e| edges.push((e.id.to_string(), e.edge_type)))
            .unwrap();
        edges.sort();
        edges
    }
}

const CODE: &[(&str, &[&str])] = &[
    (
        "src/db.rs",
        &[
            "db/Store#",
            "db/impl#[Store]open().",
            "db/impl#[Store]recall().",
            "db/impl#[Store]run_insert_hooks().",
            "db/impl#[Store]insert().",
            "db/Store#graph_index.",
            "db/Options#max_edges.",
        ],
    ),
    (
        "src/plugin.rs",
        &[
            "plugin/GraphIndex#",
            "plugin/GraphIndex#edge_limit().",
            "plugin/Failure#",
            "plugin/Failure#NotFound#",
        ],
    ),
    (
        "src/engine.rs",
        &[
            "engine/impl#[`Engine<'a>`][GraphIndex]edge_limit().",
            "engine/impl#[`Engine<'a>`]insert().",
            "engine/NotFound#",
        ],
    ),
    (
        "src/tools.rs",
        &["tools/release().", "tools/snapshot_all()."],
    ),
    (
        "tests/all.rs",
        &["temp_store().", "a_full_graph_takes_no_more()."],
    ),
];

#[test]
fn a_name_in_a_memory_is_linked_to_the_code_it_stands_for() {
    let repo = Repo::new(CODE);
    for (text, meant) in [
        (
            "`run_insert_hooks` runs twice",
            &["db/impl#[Store]run_insert_hooks()."][..],
        ),
        ("Call snapshot_all first", &["tools/snapshot_all()."]),
        // Stored as `graph_index`, which is a field here.
        ("GraphIndex got a new method", &["plugin/GraphIndex#"]),
        ("`Store::recall()` is slow", &["db/impl#[Store]recall()."]),
        (
            "`Engine::insert` and `Store::insert` differ",
            &[
                "db/impl#[Store]insert().",
                "engine/impl#[`Engine<'a>`]insert().",
            ],
        ),
        // The module it is in, or the crate.
        ("`tools::snapshot_all`", &["tools/snapshot_all()."]),
        ("`app::snapshot_all`", &["tools/snapshot_all()."]),
        // Once for the trait and once for the engine, but one thing.
        ("`edge_limit` is new", &["plugin/GraphIndex#edge_limit()."]),
        (
            "`Failure::NotFound` is returned",
            &["plugin/Failure#NotFound#"],
        ),
        (
            "`a_full_graph_takes_no_more` fails",
            &["a_full_graph_takes_no_more()."],
        ),
    ] {
        let memory = repo.remember(text);
        link_names(&repo.db).unwrap();
        assert_eq!(repo.meant_in(&memory), meant, "{text}");
    }
}

#[test]
fn a_name_that_may_be_something_else_is_left_alone() {
    let repo = Repo::new(CODE);
    for text in [
        // A word, whatever else goes by it.
        "The `release` job is red",
        "`crate::release` is a module path",
        // Two methods have it.
        "`insert` got faster",
        // A field, and one that is the name of something else.
        "Set `max_edges` to a million",
        // A type, and a variant of another one.
        "It returns NotFound",
        // Only a test helper is called that.
        "`temp_store` is gone",
        // Not in that type.
        "`Cache::run_insert_hooks` is another one",
        "`npm::snapshot_all`",
        // Not in the index at all.
        "`make_coffee` is missing",
    ] {
        let memory = repo.remember(text);
        link_names(&repo.db).unwrap();
        assert_eq!(repo.meant_in(&memory), [""; 0], "{text}");
    }
}

/// `main` of one binary has nothing to do with that of another.
#[test]
fn a_symbol_that_several_files_define_is_not_linked() {
    let files: &[(&str, &[&str])] = &[
        ("src/a.rs", &["run_all_checks()."]),
        ("src/b.rs", &["run_all_checks()."]),
    ];
    let repo = Repo::new(files);
    let memory = repo.remember("`run_all_checks` is slow");
    link_names(&repo.db).unwrap();
    assert_eq!(repo.meant_in(&memory), [""; 0]);
}

#[test]
fn the_link_follows_the_code_and_leaves_the_memory_as_it_is() {
    let repo = Repo::new(CODE);
    let memory = repo.remember("`snapshot_all` holds the lock");
    let own_links = || {
        let graph = repo.db.graph_index_ref().unwrap();
        let links = graph.edges(memory.clone(), None, axildb::Direction::Both);
        json!(links.unwrap()).to_string()
    };
    let before = own_links();

    // It is only linked by the next ingest, which says how many are.
    assert_eq!(repo.ingest(CODE), 1);
    assert_eq!(repo.meant_in(&memory), ["tools/snapshot_all()."]);

    // Again, and nothing is written.
    let edges = repo.edges();
    assert_eq!(repo.ingest(CODE), 1);
    assert_eq!(repo.edges(), edges);

    // It moves to another file.
    let moved: &[(&str, &[&str])] = &[("src/snapshot.rs", &["snapshot/snapshot_all()."])];
    assert_eq!(repo.ingest(moved), 1);
    assert_eq!(repo.meant_in(&memory), ["snapshot/snapshot_all()."]);

    // A second one appears, so it is open which is meant.
    let twice: &[(&str, &[&str])] = &[
        ("src/snapshot.rs", &["snapshot/snapshot_all()."]),
        ("src/tools.rs", &["tools/snapshot_all()."]),
    ];
    assert_eq!(repo.ingest(twice), 0);
    assert_eq!(repo.meant_in(&memory), [""; 0]);

    // It is back, then deleted. Its symbol goes: the link keeps nothing.
    assert_eq!(repo.ingest(moved), 1);
    assert_eq!(repo.ingest(&[("src/lib.rs", &["other_things()."])]), 0);
    assert_eq!(repo.likeliest("snapshot_all"), [""; 0]);
    assert!(repo.edges().iter().all(|(_, kind)| kind != EDGE_NAMES));

    assert_eq!(own_links(), before);
}

#[test]
fn a_link_somebody_made_by_hand_stays() {
    let repo = Repo::new(CODE);
    let of = |name: &str| {
        let rows = repo.db.list("_entities").unwrap();
        let is_it = |id: &str| id.ends_with(name);
        let row = rows
            .into_iter()
            .find(|row| row.data["canonical_id"].as_str().is_some_and(is_it));
        row.unwrap().id
    };
    let (a, b) = (of("snapshot_all()."), of("recall()."));
    repo.db.relate(&a, EDGE_NAMES, &b, None).unwrap();
    let edges = repo.edges();
    repo.ingest(CODE);
    assert_eq!(link_names(&repo.db).unwrap(), NameLinks::default());
    assert_eq!(repo.edges(), edges);
}

#[test]
fn what_somebody_asks_about_comes_with_the_likeliest_first() {
    let repo = Repo::new(&[
        (
            "src/cli.rs",
            &[
                "cli/Command#insert.",
                "cli/run().->db/impl#[Store]insert().",
            ],
        ),
        (
            "src/db.rs",
            &["db/impl#[Store]insert().", "db/Tables#insert().", "insert/"],
        ),
        ("src/mem.rs", &["mem/impl#[Mem][Tables]insert()."]),
        ("tests/all.rs", &["insert()."]),
    ]);
    // The one that is called, the other declaration, what implements it, the
    // field, the module, the one in a test.
    assert_eq!(
        repo.likeliest("insert"),
        [
            "db/impl#[Store]insert().",
            "db/Tables#insert().",
            "mem/impl#[Mem][Tables]insert().",
            "cli/Command#insert.",
            "insert/",
            "insert().",
        ]
    );
    assert_eq!(
        repo.likeliest("Mem::insert"),
        ["mem/impl#[Mem][Tables]insert()."]
    );
    assert_eq!(repo.likeliest("nothing::insert"), [""; 0]);
    assert_eq!(repo.likeliest("nothing"), [""; 0]);

    let rows = repo.db.list("_entities").unwrap();
    let found = SymbolNames::new(&rows).matching(&repo.db, "insert");
    let as_likely: Vec<bool> = found.iter().map(|m| m.is_as_likely).collect();
    assert_eq!(as_likely, [true, true, false, false, false, false]);
}

/// "No trait change" has the words of a declaration, `trait change`.
#[test]
fn a_declaration_is_never_taken_for_a_field_or_a_library() {
    let files: &[(&str, &[&str])] = &[(
        "src/a.rs",
        &[
            "Trend#change.",
            "run().->rust-analyzer cargo tokio 1.40.0 task/spawn().",
        ],
    )];
    let repo = Repo::new(files);
    for name in ["change", "spawn"] {
        let kind = json!({"code_symbol": {"lang_hint": "rust"}});
        let id = format!("provisional:{name}");
        let entity = json!({"name": name, "canonical_id": id, "entity_type": kind});
        repo.db.insert("_entities", entity).unwrap();
    }
    repo.ingest(files);
    let rows = repo.db.list("_entities").unwrap();
    let stay = rows.iter().filter(|row| {
        let id = row.data["canonical_id"].as_str().unwrap();
        id.starts_with("provisional:") && row.data.get("_merged_into").is_none()
    });
    assert_eq!(stay.count(), 2);
}
