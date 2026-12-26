//! An ingest replaces what earlier ones of the same project left, and nothing
//! else.
//!
//! Most tests compare the whole graph with what a fresh ingest gives, so that
//! nothing has to be listed that should be gone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::Arc;

use axil_core::plugin::{Capability, Engine};
use axil_core::{
    Axil, AxilError, Direction, EdgeInfo, GraphIndex, Record, RecordId, TraversalStep,
};
use axil_graph::GraphEngine;
use axil_scip::proto::{self, symbol_role};
use axil_scip::{ingest_scip, ingest_scip_opts, missing_projects, remove_sources};
use axil_scip::{EdgeSource, IngestOptions, IngestReport};
use prost::Message;
use serde_json::{json, Value};

// ── Building an index ───────────────────────────────────────────────

fn occurrence(symbol: &str, line: i32, roles: i32) -> proto::Occurrence {
    proto::Occurrence {
        range: vec![line, 4, 10],
        symbol: symbol.into(),
        symbol_roles: roles,
        ..Default::default()
    }
}

/// A definition on `line` that spans the nine lines after it, and what it
/// names there.
fn def(symbol: &str, line: i32, names: &[&str]) -> Vec<proto::Occurrence> {
    let mut definition = occurrence(symbol, line, symbol_role::DEFINITION);
    definition.enclosing_range = vec![line, 0, line + 9, 0];
    let mut all = vec![definition];
    for (i, name) in names.iter().enumerate() {
        all.push(occurrence(name, line + 1 + i as i32, 0));
    }
    all
}

fn doc(path: &str, definitions: Vec<Vec<proto::Occurrence>>) -> proto::Document {
    let occurrences: Vec<proto::Occurrence> = definitions.concat();
    let symbols = occurrences
        .iter()
        .filter(|o| o.symbol_roles & symbol_role::DEFINITION != 0)
        .map(|o| proto::SymbolInformation {
            symbol: o.symbol.clone(),
            ..Default::default()
        })
        .collect();
    proto::Document {
        language: "Rust".into(),
        relative_path: path.into(),
        occurrences,
        symbols,
        ..Default::default()
    }
}

/// An index that `tool` made of the project in `dir`, under the repository
/// at `repo`.
fn index(tool: &str, repo: &Path, dir: &str, documents: Vec<proto::Document>) -> proto::Index {
    proto::Index {
        metadata: Some(proto::Metadata {
            tool_info: Some(proto::ToolInfo {
                name: tool.into(),
                ..Default::default()
            }),
            project_root: format!("file://{}", repo.join(dir).display()),
            ..Default::default()
        }),
        documents,
        ..Default::default()
    }
}

// ── A database, and a graph that can fail ───────────────────────────

/// The graph engine, until it has made `writes_left` writes. The write after
/// that fails, as do all others: half done, or, with `after_writing`, done in
/// full, which is a kill before anything that would have come next.
struct Failing {
    inner: GraphEngine,
    writes_left: AtomicIsize,
    after_writing: AtomicBool,
    /// How many edges it takes, as far as it says.
    limit: AtomicUsize,
}

impl Failing {
    fn fail_after(&self, writes: usize, after_writing: bool) {
        self.after_writing.store(after_writing, Ordering::Relaxed);
        self.writes_left.store(writes as isize, Ordering::Relaxed);
    }

    fn fail_no_more(&self) {
        self.writes_left.store(isize::MAX, Ordering::Relaxed);
    }

    fn may_write(&self) -> bool {
        self.writes_left.fetch_sub(1, Ordering::Relaxed) > 0
    }

    /// How many of `n` the write that fails still does.
    fn part(&self, n: usize) -> usize {
        match self.after_writing.load(Ordering::Relaxed) {
            true => n,
            false => n / 2,
        }
    }
}

fn failure<T>() -> axil_core::Result<T> {
    Err(AxilError::plugin("the test's graph fails here"))
}

impl Engine for Failing {
    fn name(&self) -> &str {
        "graph"
    }
    fn capabilities(&self) -> Vec<Capability> {
        self.inner.capabilities()
    }
    fn on_record_insert(&self, record: &Record) -> axil_core::Result<()> {
        self.inner.on_record_insert(record)
    }
    fn on_record_delete(&self, id: &RecordId) -> axil_core::Result<()> {
        self.inner.on_record_delete(id)
    }
    fn on_records_delete(&self, ids: &[RecordId]) -> axil_core::Result<()> {
        if self.may_write() {
            return self.inner.on_records_delete(ids);
        }
        self.inner.on_records_delete(&ids[..self.part(ids.len())])?;
        failure()
    }
}

impl GraphIndex for Failing {
    fn relate(
        &self,
        from: RecordId,
        edge_type: &str,
        to: RecordId,
        props: Value,
    ) -> axil_core::Result<RecordId> {
        self.inner.relate(from, edge_type, to, props)
    }
    fn relate_batch(
        &self,
        edges: Vec<(RecordId, String, RecordId, Value)>,
    ) -> axil_core::Result<Vec<RecordId>> {
        // All or nothing, being one transaction.
        let may_write = self.may_write();
        if may_write || self.part(1) == 1 {
            let ids = self.inner.relate_batch(edges)?;
            return if may_write { Ok(ids) } else { failure() };
        }
        failure()
    }
    fn unrelate(&self, edge_id: &RecordId) -> axil_core::Result<bool> {
        self.inner.unrelate(edge_id)
    }
    fn unrelate_batch(&self, ids: &[RecordId]) -> axil_core::Result<usize> {
        if self.may_write() {
            return self.inner.unrelate_batch(ids);
        }
        self.inner.unrelate_batch(&ids[..self.part(ids.len())])?;
        failure()
    }
    fn for_each_edge(&self, visit: &mut dyn FnMut(EdgeInfo)) -> axil_core::Result<()> {
        self.inner.for_each_edge(visit)
    }
    fn traverse(
        &self,
        start: RecordId,
        path: &[TraversalStep],
    ) -> axil_core::Result<Vec<RecordId>> {
        self.inner.traverse(start, path)
    }
    fn neighbors(
        &self,
        id: RecordId,
        edge_type: Option<&str>,
        direction: Direction,
    ) -> axil_core::Result<Vec<RecordId>> {
        self.inner.neighbors(id, edge_type, direction)
    }
    fn edges(
        &self,
        id: RecordId,
        edge_type: Option<&str>,
        direction: Direction,
    ) -> axil_core::Result<Vec<EdgeInfo>> {
        self.inner.edges(id, edge_type, direction)
    }
    fn edge_count(&self) -> usize {
        self.inner.edge_count()
    }
    fn edge_limit(&self) -> Option<usize> {
        Some(self.limit.load(Ordering::Relaxed))
    }
}

struct Repo {
    db: Axil,
    graph: Arc<Failing>,
    dir: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for project in ["py", "old"] {
            std::fs::create_dir_all(dir.path().join(project)).unwrap();
        }
        let path = dir.path().join("t.axil");
        let graph = Arc::new(Failing {
            inner: GraphEngine::open(&path).unwrap(),
            writes_left: AtomicIsize::new(isize::MAX),
            after_writing: AtomicBool::new(false),
            limit: AtomicUsize::new(usize::MAX),
        });
        let db = Axil::open(&path)
            .with_graph_index(graph.clone())
            .build()
            .unwrap();
        Repo { db, graph, dir }
    }

    fn write(&self, index: &proto::Index) -> std::path::PathBuf {
        let path = self.dir.path().join("index.scip");
        std::fs::write(&path, index.encode_to_vec()).unwrap();
        path
    }

    fn ingest(&self, index: &proto::Index) -> IngestReport {
        let path = self.write(index);
        // What a dry run announces is what a real run does.
        let dry_run = IngestOptions {
            dry_run: true,
            ..Default::default()
        };
        let before = self.everything();
        let mut announced = ingest_scip_opts(&self.db, &path, dry_run).unwrap();
        assert_eq!(self.everything(), before, "a dry run wrote something");
        let report = ingest_scip(&self.db, &path).unwrap();
        announced.applied = true;
        assert_eq!(json!(announced), json!(report));
        report
    }

    /// The project in the root of the repository.
    fn root(&self, documents: Vec<proto::Document>) -> proto::Index {
        index("rust-analyzer", self.dir.path(), "", documents)
    }

    fn note(&self, text: &str) -> RecordId {
        let note = self.db.insert("notes", json!({ "summary": text }));
        note.unwrap().id
    }

    fn link(&self, from: &RecordId, edge_type: &str, to: &RecordId, properties: Value) {
        self.graph
            .inner
            .relate(from.clone(), edge_type, to.clone(), properties)
            .unwrap();
    }

    /// A name found in the text of a note, and that note.
    fn provisional(&self, name: &str, id: &str, language: Option<&str>) -> RecordId {
        let kind = json!({"code_symbol": {"lang_hint": language}});
        let entity = json!({"name": name, "canonical_id": id, "entity_type": kind});
        let row = self.db.insert("_entities", entity).unwrap().id;
        self.link(&self.note(name), "mentions", &row, json!({}));
        row
    }

    fn entity(&self, symbol: &str) -> Option<Record> {
        let mut rows = self.db.list("_entities").unwrap();
        rows.retain(|r| r.data["canonical_id"] == symbol);
        assert!(rows.len() < 2, "{symbol} has {} rows", rows.len());
        rows.pop()
    }

    fn edges(&self) -> Vec<EdgeInfo> {
        let mut edges = Vec::new();
        self.graph
            .inner
            .for_each_edge(&mut |e| edges.push(e))
            .unwrap();
        edges.sort_by(|a, b| a.id.cmp(&b.id));
        edges
    }

    /// Every row and edge as stored, ids and times included.
    fn everything(&self) -> Vec<String> {
        let tables = ["_entities", "_scip_aliases", "_idx_files", "notes"];
        let rows = tables.iter().flat_map(|t| self.db.list(t).unwrap());
        let mut all: Vec<String> = rows.map(|r| serde_json::to_string(&r).unwrap()).collect();
        all.extend(self.edges().iter().map(|e| json!(e).to_string()));
        all.sort();
        all
    }

    fn graph(&self) -> Graph {
        let mut names: BTreeMap<RecordId, String> = BTreeMap::new();
        let mut graph = Graph::default();
        for row in self.db.list("_entities").unwrap() {
            let symbol = row.data["canonical_id"].as_str().unwrap().to_string();
            names.insert(row.id, symbol.clone());
            graph.entities.push((symbol, row.data.to_string()));
        }
        for row in self.db.list("_idx_files").unwrap() {
            let path = row.data["path"].as_str().unwrap().to_string();
            names.insert(row.id, path.clone());
            graph.files.push(path);
        }
        for row in self.db.list("notes").unwrap() {
            names.insert(row.id, row.data["summary"].as_str().unwrap().to_string());
        }
        for row in self.db.list("_scip_aliases").unwrap() {
            graph.aliases.push((
                row.data["canonical_id"].as_str().unwrap().to_string(),
                row.data.to_string(),
            ));
        }
        for e in self.edges() {
            let name = |id| names.get(id).cloned().unwrap_or("(missing)".into());
            let edge = (name(&e.from), e.edge_type, name(&e.to), e.properties);
            if edge.3.get("confidence").is_some() {
                let (from, edge_type, to, properties) = edge;
                graph
                    .edges
                    .push([from, edge_type, to, properties.to_string()]);
            } else {
                graph.links.push([edge.0, edge.1, edge.2]);
                graph.link_properties.push(edge.3.to_string());
            }
        }
        graph.edges.sort();
        graph.links.sort();
        graph.link_properties.sort();
        graph.entities.sort();
        graph.aliases.sort();
        graph.files.sort();
        graph
    }

    /// Make the edges look as an earlier version of the ingest left them.
    fn forget_sources(&self) {
        for e in self.edges() {
            if e.properties.get("scip_source").is_some() {
                self.graph.inner.unrelate(&e.id).unwrap();
                let properties = json!({
                    "confidence": e.properties["confidence"],
                    "scip_grounded": true,
                });
                self.link(&e.from, &e.edge_type, &e.to, properties);
            }
        }
    }
}

/// A graph by names in place of ids, in order, with every duplicate.
#[derive(Debug, Default, PartialEq)]
struct Graph {
    /// Those an index accounts for.
    edges: Vec<[String; 4]>,
    /// The others.
    links: Vec<[String; 3]>,
    link_properties: Vec<String>,
    entities: Vec<(String, String)>,
    aliases: Vec<(String, String)>,
    files: Vec<String>,
}

impl Graph {
    /// Leave out the symbols that are only there because a memory is linked
    /// to them, which a fresh ingest has no way to know of.
    fn without_symbols_kept_for_links(mut self) -> Self {
        let in_use: BTreeSet<&String> = self.edges.iter().flat_map(|e| [&e[0], &e[2]]).collect();
        let kept: BTreeSet<String> = self
            .links
            .iter()
            .flat_map(|e| [&e[0], &e[2]])
            .filter(|name| !in_use.contains(name))
            .cloned()
            .collect();
        self.entities.retain(|(symbol, _)| !kept.contains(symbol));
        self.aliases.retain(|(symbol, _)| !kept.contains(symbol));
        self.links.clear();
        self
    }

    /// Fail with what differs, not with both graphs.
    fn assert_is(&self, expected: &Graph, context: &str) {
        fn differ<T: Clone + std::fmt::Debug + Ord>(have: &[T], want: &[T]) -> Vec<String> {
            let mut left = want.to_vec();
            let mut differences = Vec::new();
            for item in have {
                match left.iter().position(|other| other == item) {
                    Some(at) => drop(left.remove(at)),
                    None => differences.push(format!("too much: {item:?}")),
                }
            }
            differences.extend(left.iter().map(|item| format!("missing:  {item:?}")));
            differences
        }
        let differences = [
            differ(&self.edges, &expected.edges),
            differ(&self.links, &expected.links),
            differ(&self.entities, &expected.entities),
            differ(&self.aliases, &expected.aliases),
            differ(&self.files, &expected.files),
        ]
        .concat();
        assert!(
            differences.is_empty(),
            "{context}\n{}",
            differences.join("\n")
        );
    }
}

const RUN: &str = "rust-analyzer cargo app 0.1.0 main/run().";
const LOGIN: &str = "rust-analyzer cargo app 0.1.0 auth/login().";
const CONFIG: &str = "rust-analyzer cargo app 0.1.0 config/Config#";
const SPAWN: &str = "rust-analyzer cargo tokio 1.40.0 task/spawn().";

/// `run` calls `login` and `spawn`, and uses `Config`.
fn app() -> Vec<proto::Document> {
    vec![
        doc("src/main.rs", vec![def(RUN, 1, &[LOGIN, SPAWN, CONFIG])]),
        doc("src/auth.rs", vec![def(LOGIN, 1, &[CONFIG])]),
        doc("src/config.rs", vec![def(CONFIG, 1, &[])]),
    ]
}

/// The same project at another version.
fn at_version(documents: Vec<proto::Document>, version: &str) -> Vec<proto::Document> {
    let renamed = |symbol: &str| symbol.replace(" app 0.1.0 ", &format!(" app {version} "));
    let mut documents = documents;
    for doc in &mut documents {
        for o in &mut doc.occurrences {
            o.symbol = renamed(&o.symbol);
        }
        for s in &mut doc.symbols {
            s.symbol = renamed(&s.symbol);
        }
    }
    documents
}

// ── One thing at a time ─────────────────────────────────────────────

#[test]
fn the_same_index_again_changes_nothing() {
    let repo = Repo::new();
    let first = repo.ingest(&repo.root(app()));
    assert_eq!(first.source, "rust:.");
    assert_eq!(first.edges_added, first.total_edges());
    let before = repo.everything();
    let again = repo.ingest(&repo.root(app()));
    assert_eq!(repo.everything(), before);
    assert_eq!(
        (
            again.edges_added,
            again.edges_removed,
            again.entities_created
        ),
        (0, 0, 0)
    );
    assert_eq!(again.total_edges(), first.total_edges());
}

#[test]
fn what_an_index_no_longer_says_is_removed() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    // `login` is gone and with it auth.rs. `run` no longer spawns, and
    // `Config` has moved to another file.
    let edited = vec![
        doc("src/main.rs", vec![def(RUN, 5, &[CONFIG])]),
        doc("src/settings.rs", vec![def(CONFIG, 3, &[])]),
    ];
    let report = repo.ingest(&repo.root(edited.clone()));

    let fresh = Repo::new();
    fresh.ingest(&fresh.root(edited));
    repo.graph().assert_is(&fresh.graph(), "");
    assert_eq!(report.edges_added, 1, "`Config` in settings.rs");
    assert_eq!(report.edges_removed, 5);
    assert_eq!(report.entities_removed, 2, "`login` and `spawn`");
}

#[test]
fn what_is_not_from_an_index_stays() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let note = repo.note("login must stay constant time");
    let [run, login, spawn] = [RUN, LOGIN, SPAWN].map(|s| repo.entity(s).unwrap().id);
    repo.link(&note, "mentions", &login, json!({}));
    // An agent's own edges, of types the ingest uses as well.
    repo.link(&run, "calls", &login, json!({"by": "agent"}));
    repo.link(&spawn, "calls", &run, json!({}));
    let links = repo.graph().links;
    // Nothing links to this one, and it only sounds like a symbol.
    let word = json!({"name": "Local Storage", "canonical_id": "local storage", "source_text": "Local Storage"});
    let word = repo.db.insert("_entities", word).unwrap().id;

    repo.ingest(&repo.root(vec![doc("src/main.rs", vec![def(RUN, 1, &[])])]));
    let graph = repo.graph();
    assert_eq!(graph.links, links);
    assert!(repo.db.get(&word).unwrap().is_some());
    assert_eq!(graph.edges.len(), 1, "{:?}", graph.edges);
    // The function is gone from the code, and its row with no place there.
    // What is known about it is still found by its name.
    assert_eq!(repo.entity(LOGIN).unwrap().data.get("def_path"), None);
    let found = repo.db.resolve_entity_alias("login", &["file:src/auth.rs"]);
    assert_eq!(found.unwrap(), None);
    assert_eq!(repo.entity(LOGIN).unwrap().id, login);
    let found = repo.db.resolve_entity_alias("login", &["global"]);
    assert_eq!(found.unwrap().as_deref(), Some(LOGIN));
}

#[test]
fn a_new_version_takes_over_the_symbols_of_the_one_before() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let note = repo.note("why login retries");
    let login = repo.entity(LOGIN).unwrap().id;
    repo.link(&note, "mentions", &login, json!({}));
    let edges: Vec<RecordId> = repo.edges().into_iter().map(|e| e.id).collect();

    let next = at_version(app(), "0.2.0");
    let report = repo.ingest(&repo.root(next.clone()));
    assert_eq!(report.entities_carried_over, 3);
    assert_eq!((report.entities_created, report.entities_removed), (0, 0));
    // Same rows, so every edge is still right.
    let after: Vec<RecordId> = repo.edges().into_iter().map(|e| e.id).collect();
    assert_eq!(after, edges);
    let new_login = LOGIN.replace("0.1.0", "0.2.0");
    assert_eq!(repo.entity(&new_login).unwrap().id, login);

    let fresh = Repo::new();
    fresh.ingest(&fresh.root(next));
    repo.graph()
        .without_symbols_kept_for_links()
        .assert_is(&fresh.graph(), "");
}

#[test]
fn links_to_several_earlier_versions_meet_on_the_current_one() {
    let repo = Repo::new();
    // Each release made its own rows, before an ingest took them over.
    let mut notes = Vec::new();
    for version in ["0.0.1", "0.0.2"] {
        let symbol = LOGIN.replace("0.1.0", version);
        let row = repo
            .db
            .insert(
                "_entities",
                json!({"name": "login", "canonical_id": symbol, "source_text": "scip",
                "entity_type": {"code_symbol": {"lang_hint": "rust"}}}),
            )
            .unwrap();
        repo.db
            .insert(
                "_scip_aliases",
                json!({"alias": "login", "scope": "global", "canonical_id": symbol}),
            )
            .unwrap();
        let note = repo.note(version);
        repo.link(&note, "mentions", &row.id, json!({"weight": 2}));
        repo.link(&note, "mentions", &row.id, json!({"why": version}));
        // Once more on both: a link the current row will have already.
        if let Some(first) = notes.first() {
            repo.link(first, "mentions", &row.id, json!({"weight": 2}));
        }
        notes.push(note);
    }
    repo.ingest(&repo.root(app()));

    // Two of each note, which differ in their properties.
    let graph = repo.graph();
    let on_login = |note: &str| [note, "mentions", LOGIN].map(String::from);
    assert_eq!(
        graph.links,
        ["0.0.1", "0.0.1", "0.0.2", "0.0.2"].map(on_login)
    );
    let two = json!({"weight": 2}).to_string();
    let [first, second] = ["0.0.1", "0.0.2"].map(|v| json!({"why": v}).to_string());
    assert_eq!(graph.link_properties, [two.clone(), two, first, second]);
    let fresh = Repo::new();
    fresh.ingest(&fresh.root(app()));
    repo.graph()
        .without_symbols_kept_for_links()
        .assert_is(&fresh.graph(), "");
    let found = repo.db.resolve_entity_alias("login", &["global"]);
    assert_eq!(found.unwrap().as_deref(), Some(LOGIN));
}

#[test]
fn projects_do_not_touch_each_other() {
    let repo = Repo::new();
    let old = |documents| index("rust-analyzer", repo.dir.path(), "old", documents);
    // `old` is a checkout of an earlier version of the same package.
    let earlier = at_version(app(), "0.0.9");
    assert_eq!(repo.ingest(&old(earlier.clone())).source, "rust:old");
    repo.ingest(&repo.root(app()));
    let both = repo.graph();
    assert_eq!(both.edges.len(), 2 * 7);

    // Each finds its own as it left it, though both name `spawn`.
    for again in [old(earlier.clone()), repo.root(app()), old(earlier)] {
        let report = repo.ingest(&again);
        assert_eq!(
            (report.edges_added, report.edges_removed),
            (0, 0),
            "{}",
            report.source
        );
        assert_eq!(
            (report.entities_carried_over, report.entities_removed),
            (0, 0)
        );
        repo.graph().assert_is(&both, &report.source);
    }

    // One of them shrinks to nothing but an empty file.
    let report = repo.ingest(&old(vec![doc("src/main.rs", vec![])]));
    assert_eq!(report.edges_removed, 7);
    let fresh = Repo::new();
    fresh.ingest(&fresh.root(app()));
    assert_eq!(repo.graph().edges, fresh.graph().edges);
    assert_eq!(repo.graph().entities, fresh.graph().entities);
}

/// Packages without a name all go by the same one.
#[test]
fn unnamed_projects_leave_each_others_symbols_alone() {
    let repo = Repo::new();
    let symbol = |rest: &str| format!("scip-typescript npm . . src/`a.ts`/{rest}().");
    let [show, open, close] = ["show", "open", "close"].map(symbol);
    let project = |dir, names: &str, uses: &[&str]| {
        let file = doc(
            "src/a.ts",
            vec![def(&show, 1, uses), def(&symbol(names), 20, &[])],
        );
        index("scip-typescript", repo.dir.path(), dir, vec![file])
    };
    // Both define `show`, and the second one calls what the first defines.
    let web = project("web", "open", &[]);
    let admin = project("admin", "close", &[&open]);
    let ingest_both = || [&web, &admin].map(|index| repo.ingest(index).source);
    ingest_both();
    let place = |symbol: &str| repo.entity(symbol).unwrap().data["def_path"].clone();
    let check = || {
        assert_eq!(place(&open), "web/src/a.ts");
        assert_eq!(place(&close), "admin/src/a.ts");
        assert_eq!(place(&show), "web/src/a.ts", "the first one's");
        for (name, dir, symbol) in [
            ("open", "web", &open),
            ("show", "web", &show),
            ("show", "admin", &show),
            ("close", "admin", &close),
        ] {
            let scope = format!("file:{dir}/src/a.ts");
            let found = repo.db.resolve_entity_alias(name, &[&scope]).unwrap();
            assert_eq!(found.as_ref(), Some(symbol), "{name} in {dir}");
        }
    };
    check();
    let before = repo.everything();
    ingest_both();
    assert_eq!(repo.everything(), before);

    // What moves within one of them moves.
    let mut moved = web.clone();
    moved.documents[0].relative_path = "src/b.ts".into();
    repo.ingest(&moved);
    assert_eq!(place(&open), "web/src/b.ts");
    assert_eq!(place(&show), "web/src/b.ts");
    let find = |scope| repo.db.resolve_entity_alias("show", &[scope]).unwrap();
    assert_eq!(find("file:web/src/a.ts"), None);
    assert_eq!(find("file:web/src/b.ts").as_ref(), Some(&show));
    assert_eq!(find("file:admin/src/a.ts").as_ref(), Some(&show));

    // And what is gone with one of them is no longer said of `show`.
    let gone = |source: EdgeSource| source == EdgeSource::Project("typescript:web");
    remove_sources(&repo.db, &gone, false).unwrap();
    assert_eq!(repo.entity(&show).unwrap().data.get("def_path"), None);
    assert_eq!(find("file:web/src/b.ts"), None);
    assert_eq!(find("file:admin/src/a.ts").as_ref(), Some(&show));
    repo.ingest(&admin);
    assert_eq!(place(&show), "admin/src/a.ts");
}

#[test]
fn a_symbol_with_two_rows_keeps_its_names_with_the_row_that_stays() {
    let repo = Repo::new();
    // One row an agent's note is linked to, and later the one of the ingest,
    // from before it looked for the first.
    let row = json!({"name": "login", "canonical_id": LOGIN, "source_text": "scip"});
    let kept = repo.db.insert("_entities", row.clone()).unwrap().id;
    let note = repo.note("login is slow");
    repo.link(&note, "mentions", &kept, json!({}));
    let made = json!({"confidence": "heuristic", "scip_grounded": true});
    let second = repo.db.insert("_entities", row).unwrap().id;
    let file = json!({"path": "src/auth.rs", "_scip_stub": true});
    let file = repo.db.insert("_idx_files", file).unwrap().id;
    repo.link(&second, "defined_in", &file, made);
    let alias = json!({"alias": "login", "scope": "global", "canonical_id": LOGIN});
    repo.db.insert("_scip_aliases", alias).unwrap();

    repo.ingest(&repo.root(vec![doc("src/main.rs", vec![def(RUN, 1, &[])])]));
    assert_eq!(repo.entity(LOGIN).unwrap().id, kept);
    let found = repo.db.resolve_entity_alias("login", &["global"]);
    assert_eq!(found.unwrap().as_deref(), Some(LOGIN));
}

/// A kill can come between any two writes. The link of a memory to a symbol
/// that moves to a new row is the one thing no index could restore.
#[test]
fn a_kill_at_any_write_loses_no_link() {
    let lib = |version| format!("rust-analyzer cargo lib {version}.0 text/trim().");
    let defines = |version| doc("src/text.rs", vec![def(&lib(version), 1, &[])]);
    let mut interrupted = 0;
    // Also with two names in memories, of which one becomes the symbol and
    // the other is merged into it.
    for case in 0..28 {
        let (writes, after_writing, named) = (case / 4, case & 1 == 1, case & 2 == 2);
        let repo = Repo::new();
        let old = |document| index("rust-analyzer", repo.dir.path(), "old", vec![document]);
        repo.ingest(&old(defines(1)));
        // Stays at 1.0, so that 2.0 gets a row of its own.
        let user = doc("src/main.rs", vec![def(RUN, 1, &[&lib(1)])]);
        repo.ingest(&repo.root(vec![user]));
        let row = repo.entity(&lib(1)).unwrap().id;
        repo.link(&repo.note("a note"), "mentions", &row, json!({"by": "me"}));
        if named {
            repo.provisional("trim", "provisional:1", Some("rust"));
            repo.provisional("trim", "provisional:2", Some("rust"));
        }

        let next = repo.write(&old(defines(2)));
        repo.graph.fail_after(writes, after_writing);
        interrupted += usize::from(ingest_scip(&repo.db, &next).is_err());
        repo.graph.fail_no_more();
        ingest_scip(&repo.db, &next).unwrap();

        let graph = repo.graph();
        let mention = |note: &str| [note, "mentions", &lib(2)].map(String::from);
        let context = format!("after {writes} writes, {after_writing}, {named}");
        let mut mentions = vec![mention("a note")];
        if named {
            mentions.extend([mention("trim"), mention("trim")]);
            let merged = repo.entity("provisional:2").unwrap();
            assert_eq!(merged.data["_merged_into"], lib(2), "{context}");
        }
        assert_eq!(graph.links, mentions, "{context}");
        assert_eq!(graph.edges.len(), 3, "{context}: {:?}", graph.edges);
        let rows = 3 + usize::from(named);
        assert_eq!(graph.entities.len(), rows, "{context}");
    }
    assert!(interrupted >= 16, "only {interrupted} were interrupted");
}

#[test]
fn a_project_that_is_gone_is_removed_on_request() {
    let repo = Repo::new();
    let python = |documents| index("scip-python", repo.dir.path(), "py", documents);
    let main = "scip-python python tool 1.0 main/start().";
    let start = vec![doc("main.py", vec![def(main, 1, &[SPAWN])])];
    repo.ingest(&python(start));
    let note = repo.note("start is slow");
    repo.ingest(&repo.root(app()));

    // `src/main.rs` is there; main.py is not, nor anything else of `py`.
    let write = |path: &str| {
        let path = repo.dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    };
    write("src/main.rs");
    write("main.py");
    let missing = missing_projects(&repo.db).unwrap();
    assert_eq!(missing, BTreeSet::from(["python:py".to_string()]));
    write("py/main.py");
    assert!(missing_projects(&repo.db).unwrap().is_empty());
    // The indexer was here first and has removed the file's row, and the edge
    // to it. The directory has to be gone then.
    let mut files = repo.db.list("_idx_files").unwrap();
    files.retain(|f| f.data["path"] == "py/main.py");
    let [file] = files.try_into().unwrap();
    repo.db.delete(&file.id).unwrap();
    assert!(missing_projects(&repo.db).unwrap().is_empty());
    std::fs::remove_dir_all(repo.dir.path().join("py")).unwrap();
    assert_eq!(missing_projects(&repo.db).unwrap(), missing);

    let asked = std::cell::RefCell::new(Vec::new());
    let ask = |source: EdgeSource| {
        asked.borrow_mut().push(format!("{source:?}"));
        source == EdgeSource::Project("python:py")
    };
    let before = repo.everything();
    let announced = remove_sources(&repo.db, &ask, true).unwrap();
    assert_eq!(repo.everything(), before);
    let removed = remove_sources(&repo.db, &ask, false).unwrap();
    assert_eq!(json!(announced), json!(removed));
    assert_eq!(removed.sources, BTreeMap::from([("python:py".into(), 1)]));
    assert_eq!((removed.edges_removed, removed.entities_removed), (1, 1));
    // Asked once each, in each of the two calls.
    asked.borrow_mut().sort();
    let once = ["python:py", "rust:."].map(|s| format!("{:?}", EdgeSource::Project(s)));
    assert_eq!(*asked.borrow(), once.map(|s| [s.clone(), s]).concat());

    repo.db.delete(&note).unwrap();
    let fresh = Repo::new();
    fresh.ingest(&fresh.root(app()));
    repo.graph().assert_is(&fresh.graph(), "");

    // What a memory is linked to stays, but not as if it were still there.
    let login = repo.entity(LOGIN).unwrap().id;
    repo.link(&repo.note("why it retries"), "mentions", &login, json!({}));
    let root = |source: EdgeSource| source == EdgeSource::Project("rust:.");
    // Also when the attempt before got no further than its first write, which
    // is to the row.
    let mut row = repo.entity(LOGIN).unwrap();
    for field in ["def_path", "def_line_start", "def_line_end"] {
        row.data.as_object_mut().unwrap().remove(field).unwrap();
    }
    row.data["entity_type"] = json!({ "code_symbol": { "lang_hint": null } });
    repo.db.storage().insert_batch(&[row]).unwrap();
    // And when the one after that only failed to remove the edges.
    repo.graph.fail_after(0, false);
    let untouched = repo.graph().aliases;
    assert!(untouched.iter().filter(|a| a.0 == LOGIN).count() > 1);
    remove_sources(&repo.db, &root, false).unwrap_err();
    repo.graph.fail_no_more();
    remove_sources(&repo.db, &root, false).unwrap();
    let left = repo.graph();
    assert_eq!((left.edges.len(), left.entities.len()), (0, 1));
    assert_eq!(repo.entity(LOGIN).unwrap().data.get("def_path"), None);
    assert_eq!(left.aliases.len(), 1, "{:?}", left.aliases);
}

/// The aliases go by the symbol, so those of a row that is no longer defined
/// anywhere are also those of the other, which another project defines.
#[test]
fn a_symbol_with_two_rows_keeps_the_names_another_project_gives_it() {
    let shared = "scip-typescript npm . . `util.ts`/trim().";
    let project = |repo: &Repo, dir: &str, documents| {
        index("scip-typescript", repo.dir.path(), dir, documents)
    };
    let defines = || vec![doc("util.ts", vec![def(shared, 1, &[])])];
    // What the index of the first project has now, if there is one: still
    // without a name for the package, or with one.
    let unnamed = Some("scip-typescript npm . . `main.ts`/main().");
    let named = Some("scip-typescript npm a 1.0.0 `util.ts`/trim().");
    // Or as before.
    let same = Some(shared);
    let cases = [unnamed, named, same, None].map(|now| [(now, true), (now, false)]);
    for (now, remembered) in cases.concat() {
        let repo = Repo::new();
        let of_b = repo.ingest(&project(&repo, "b", defines())).source;
        let source_a = of_b.replace(":b", ":a");
        // `a` has a row of its own for the symbol, as an older ingest made it,
        // and a memory is linked to that.
        let mut row = repo.entity(shared).unwrap().data;
        row["def_path"] = json!("a/util.ts");
        let of_a = repo.db.insert("_entities", row).unwrap().id;
        let file = json!({"path": "a/util.ts", "_scip_stub": true});
        let file = repo.db.insert("_idx_files", file).unwrap().id;
        let made = json!({"confidence": "direct", "scip_source": source_a});
        repo.link(&of_a, "defined_in", &file, made);
        if remembered {
            repo.link(&repo.note("trim"), "mentions", &of_a, json!({}));
        }
        let alias = json!({"alias": "trim", "scope": "file:a/util.ts", "canonical_id": shared});
        repo.db.insert("_scip_aliases", alias).unwrap();

        if let Some(symbol) = now {
            let documents = vec![doc("util.ts", vec![def(symbol, 1, &[])])];
            let report = repo.ingest(&project(&repo, "a", documents));
            assert_eq!(report.source, source_a);
        } else {
            let a = |source: EdgeSource| source == EdgeSource::Project(&source_a);
            assert_eq!(
                remove_sources(&repo.db, &a, false).unwrap().edges_removed,
                1
            );
        }
        let mut scopes: Vec<String> = Vec::new();
        for (symbol, alias) in repo.graph().aliases {
            if symbol == shared {
                let alias: Value = serde_json::from_str(&alias).unwrap();
                scopes.push(alias["scope"].as_str().unwrap().to_string());
            }
        }
        scopes.sort();
        let is_there = now == same;
        let all = ["file:a/util.ts", "file:b/util.ts", "global", "lang:rust"];
        let expected = &all[usize::from(!is_there)..];
        assert_eq!(scopes, expected, "{now:?}, {remembered}");
        let row = repo.db.get(&of_a).unwrap();
        assert_eq!(row.is_some(), remembered || is_there);
        let place = row.and_then(|r| r.data.get("def_path").cloned());
        assert_eq!(place, is_there.then(|| json!("a/util.ts")));
    }
}

/// Two projects without a name define one symbol, each in its own file. When
/// one of them gets a name, the file is its new symbol's alone.
#[test]
fn a_symbol_only_another_project_still_defines_gives_up_this_ones_file() {
    let repo = Repo::new();
    let project = |dir: &str, symbol: &str| {
        let documents = vec![doc("a.ts", vec![def(symbol, 1, &[])])];
        index("scip-typescript", repo.dir.path(), dir, documents)
    };
    let shared = "scip-typescript npm . . `a.ts`/show().";
    let named = "scip-typescript npm web 1.0.0 `a.ts`/show().";
    repo.ingest(&project("web", shared));
    repo.ingest(&project("admin", shared));
    assert_eq!(repo.entity(shared).unwrap().data["def_path"], "web/a.ts");
    repo.ingest(&project("web", named));
    let found = |file: &str| repo.db.resolve_entity_alias("show", &[file]).unwrap();
    assert_eq!(found("file:web/a.ts").as_deref(), Some(named));
    assert_eq!(found("file:admin/a.ts").as_deref(), Some(shared));
    assert_ne!(
        repo.entity(shared).unwrap().data.get("def_path"),
        Some(&json!("web/a.ts"))
    );
    // Its own project's next index says where that is.
    repo.ingest(&project("admin", shared));
    assert_eq!(repo.entity(shared).unwrap().data["def_path"], "admin/a.ts");
}

/// Another project's edge to a file whose row is gone does not say that the
/// project still defines the symbol.
#[test]
fn a_leftover_of_another_project_does_not_hold_a_symbols_place() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let login = repo.entity(LOGIN).unwrap().id;
    repo.link(&repo.note("why it retries"), "mentions", &login, json!({}));
    let made = json!({"confidence": "direct", "scip_source": "rust:old"});
    repo.link(&login, "defined_in", &RecordId::new(), made.clone());
    // So the next version takes over the row, as it does without that edge.
    repo.ingest(&repo.root(at_version(app(), "0.2.0")));
    let current = LOGIN.replace("0.1.0", "0.2.0");
    assert_eq!(repo.entity(&current).unwrap().id, login);
    repo.ingest(&repo.root(app()));
    assert_eq!(repo.entity(LOGIN).unwrap().id, login);

    repo.link(&login, "defined_in", &RecordId::new(), made);
    let renamed = "rust-analyzer cargo server 0.1.0 auth/login().";
    let auth = doc("src/auth.rs", vec![def(renamed, 1, &[])]);
    repo.ingest(&repo.root(vec![auth]));
    assert_eq!(repo.entity(LOGIN).unwrap().data.get("def_path"), None);
    let aliases = repo.graph().aliases;
    assert_eq!(aliases.iter().filter(|a| a.0 == LOGIN).count(), 1);
}

#[test]
fn a_package_gets_another_name() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let login = repo.entity(LOGIN).unwrap().id;
    repo.link(&repo.note("why it retries"), "mentions", &login, json!({}));
    let renamed = "rust-analyzer cargo server 0.1.0 auth/login().";
    let auth = doc("src/auth.rs", vec![def(renamed, 1, &[])]);
    repo.ingest(&repo.root(vec![auth]));
    // Nothing tells that it is the same function, so the memory stays where it
    // is. But only the new one is in the file.
    assert_eq!(repo.entity(LOGIN).unwrap().data.get("def_path"), None);
    assert_eq!(
        repo.entity(renamed).unwrap().data["def_path"],
        "src/auth.rs"
    );
    let found = repo.db.resolve_entity_alias("login", &["file:src/auth.rs"]);
    assert_eq!(found.unwrap().as_deref(), Some(renamed));
}

#[test]
fn an_edge_without_its_rows_goes_with_the_next_removal() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let before = repo.everything();
    let made = json!({"confidence": "direct", "scip_grounded": true});
    let run = repo.entity(RUN).unwrap().id;
    repo.link(&RecordId::new(), "calls", &run, made.clone());
    repo.link(&run, "calls", &RecordId::new(), made);
    let removed = remove_sources(&repo.db, &|_| false, false).unwrap();
    assert_eq!((removed.edges_removed, removed.entities_removed), (2, 0));
    assert_eq!(repo.everything(), before);
}

/// Before edges recorded their project, one of another project can still tell
/// that a version is in use.
#[test]
fn an_older_edge_of_another_project_keeps_its_version() {
    let repo = Repo::new();
    let start = "scip-python python tool 1.0 main/start().";
    let main = vec![doc("main.py", vec![def(start, 1, &[LOGIN])])];
    repo.ingest(&repo.root(app()));
    repo.ingest(&index("scip-python", repo.dir.path(), "py", main));
    repo.forget_sources();
    repo.ingest(&repo.root(at_version(app(), "0.2.0")));
    let calls = |edge: &&[String; 4]| edge[0] == start && edge[1] == "calls";
    let graph = repo.graph();
    assert_eq!(graph.edges.iter().find(calls).unwrap()[2], LOGIN);
    assert!(repo.entity(&LOGIN.replace("0.1.0", "0.2.0")).is_some());
}

/// They are what a refresh of all projects is needed for. Those that this very
/// ingest removes are not.
#[test]
fn only_edges_that_stay_count_as_unrecorded() {
    let repo = Repo::new();
    let start = "scip-python python tool 1.0 main/start().";
    let main = vec![doc("main.py", vec![def(start, 1, &[LOGIN])])];
    repo.ingest(&repo.root(app()));
    repo.ingest(&index("scip-python", repo.dir.path(), "py", main));
    repo.forget_sources();
    // Its file and what it calls.
    assert_eq!(repo.ingest(&repo.root(app())).unrecorded_edges, 2);

    let made = json!({"confidence": "direct", "scip_grounded": true});
    let start = repo.entity(start).unwrap().id;
    repo.link(&start, "calls", &RecordId::new(), made);
    let report = repo.ingest(&repo.root(app()));
    assert_eq!((report.unrecorded_edges, report.edges_removed), (2, 1));
}

#[test]
fn a_package_that_is_gone_is_removed_after_every_project_was_ingested() {
    let repo = Repo::new();
    // An earlier version ingested the package under its old name, and left a
    // symbol of it without any edge.
    let renamed: Vec<proto::Document> = app()
        .into_iter()
        .map(|mut doc| {
            let old = |s: &str| s.replace(" app ", " app-old ");
            for o in &mut doc.occurrences {
                o.symbol = old(&o.symbol);
            }
            for s in &mut doc.symbols {
                s.symbol = old(&s.symbol);
            }
            doc
        })
        .collect();
    repo.ingest(&repo.root(renamed));
    repo.forget_sources();
    let alone = "rust-analyzer cargo app-old 0.1.0 main/alone().";
    let entity = json!({"name": "alone", "canonical_id": alone, "source_text": "scip"});
    repo.db.insert("_entities", entity).unwrap();
    // One of today's symbols that the index only lists.
    let mut documents = app();
    documents[0].symbols.push(proto::SymbolInformation {
        symbol: "rust-analyzer cargo app 0.1.0 main/listed().".into(),
        ..Default::default()
    });
    repo.ingest(&repo.root(documents.clone()));

    // Not every project was ingested: the edges could be of the others.
    let before = repo.everything();
    let removed = remove_sources(&repo.db, &|_| false, false).unwrap();
    assert_eq!((removed.edges_removed, removed.entities_removed), (0, 0));
    assert_eq!(repo.everything(), before);

    // Nor if it is only certain for another language.
    let python = |source: EdgeSource| source == EdgeSource::Unrecorded(Some("python"));
    remove_sources(&repo.db, &python, false).unwrap();
    assert_eq!(repo.everything(), before);

    let rust = |source: EdgeSource| source == EdgeSource::Unrecorded(Some("rust"));
    let removed = remove_sources(&repo.db, &rust, false).unwrap();
    assert_eq!(removed.sources, BTreeMap::from([("unknown".into(), 7)]));
    assert_eq!(removed.entities_removed, 4);
    let fresh = Repo::new();
    fresh.ingest(&fresh.root(documents));
    repo.graph().assert_is(&fresh.graph(), "");
    let again = remove_sources(&repo.db, &rust, false).unwrap();
    assert_eq!((again.edges_removed, again.entities_removed), (0, 0));
}

#[test]
fn an_unreadable_or_empty_index_removes_nothing() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let before = repo.everything();
    let path = repo.dir.path().join("index.scip");
    let whole = std::fs::read(&path).unwrap();

    std::fs::write(&path, &whole[..whole.len() - 3]).unwrap();
    assert!(ingest_scip(&repo.db, &path).is_err());
    std::fs::write(&path, b"").unwrap();
    ingest_scip(&repo.db, &path).unwrap();
    // Metadata only: the indexer found nothing to index.
    let report = ingest_scip(&repo.db, &repo.write(&repo.root(vec![]))).unwrap();
    assert_eq!(
        (report.source.as_str(), report.edges_removed),
        ("rust:.", 0)
    );
    assert_eq!(repo.everything(), before);
}

/// Symbols without their edges would look like a graph, and an ingest that
/// first removes what is outdated would lose a part of the one there is.
#[test]
fn an_index_that_does_not_fit_leaves_the_graph_as_it_is() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    // What adds nothing always fits.
    let count = repo.edges().len();
    repo.graph.limit.store(count - 1, Ordering::Relaxed);
    repo.ingest(&repo.root(app()));

    let new = "rust-analyzer cargo app 0.1.0 retry/again().";
    let mut documents = app();
    documents.remove(0);
    documents.push(doc("src/retry.rs", vec![def(new, 1, &[LOGIN])]));
    // Two names from memories, of a symbol it adds and of one there is.
    documents[0].symbols[0].display_name = "login".into();
    documents.last_mut().unwrap().symbols[0].display_name = "again".into();
    repo.provisional("again", "provisional:1", Some("rust"));
    repo.provisional("login", "provisional:2", Some("rust"));
    let before = repo.everything();
    let count = repo.edges().len();
    repo.graph.limit.store(count + 2, Ordering::Relaxed);
    let path = repo.write(&repo.root(documents));
    for dry_run in [true, false] {
        let options = IngestOptions {
            dry_run,
            ..Default::default()
        };
        let error = ingest_scip_opts(&repo.db, &path, options).unwrap_err();
        let error = error.to_string();
        // One of them is the link that moves to the row of `login`.
        let says = format!("has {count} edges and takes {}, so the 3", count + 2);
        assert!(error.contains(&says), "{error}");
        assert_eq!(repo.everything(), before);
    }

    repo.graph.limit.store(count + 3, Ordering::Relaxed);
    let report = ingest_scip(&repo.db, &path).unwrap();
    assert_eq!(report.provisional_upgraded, 2);
    let links = [("again", new), ("login", LOGIN)];
    let links = links.map(|(note, of)| [note, "mentions", of].map(String::from));
    assert_eq!(repo.graph().links, links);
}

#[test]
fn a_partial_index_only_adds() {
    let repo = Repo::new();
    let parts: Vec<proto::Index> = app().into_iter().map(|d| repo.root(vec![d])).collect();
    let partial = IngestOptions {
        partial: true,
        ..Default::default()
    };
    for part in &parts {
        let report = ingest_scip_opts(&repo.db, &repo.write(part), partial.clone()).unwrap();
        assert_eq!((report.edges_removed, report.entities_removed), (0, 0));
    }
    let edges = repo.graph().edges;
    let to_config = edges.iter().filter(|e| e[2] == CONFIG).count();
    assert_eq!(edges.len(), 5, "{edges:?}");
    // A part can't tell that `Config` is the project's own unless it defines
    // it, so the references to it are not in.
    assert_eq!(to_config, 0);

    let before = repo.everything();
    for part in &parts {
        let report = ingest_scip_opts(&repo.db, &repo.write(part), partial.clone()).unwrap();
        assert_eq!(report.edges_added, 0);
    }
    assert_eq!(repo.everything(), before);

    // One part at another version leaves the others as they are.
    let next = proto::Index {
        documents: vec![at_version(app(), "0.2.0").swap_remove(1)],
        ..repo.root(vec![])
    };
    let report = ingest_scip_opts(&repo.db, &repo.write(&next), partial).unwrap();
    assert_eq!(
        (report.entities_created, report.entities_carried_over),
        (1, 0)
    );
    let after = repo.everything();
    let gone: Vec<_> = before.iter().filter(|x| !after.contains(x)).collect();
    assert!(gone.is_empty(), "{gone:?}");
}

#[test]
fn an_earlier_version_that_another_project_uses_gives_up_its_place() {
    let repo = Repo::new();
    let library = |version: &str| {
        let symbol = format!("rust-analyzer cargo lib {version} text/trim().");
        (doc("src/text.rs", vec![def(&symbol, 1, &[])]), symbol)
    };
    let user = |of: &str| repo.root(vec![doc("src/main.rs", vec![def(RUN, 1, &[of])])]);
    let old = |document| index("rust-analyzer", repo.dir.path(), "old", vec![document]);
    let (first, v1) = library("1.0.0");
    let (second, v2) = library("2.0.0");
    repo.ingest(&old(first));
    repo.ingest(&user(&v1));
    let note = repo.note("trim keeps tabs");
    let row = repo.entity(&v1).unwrap().id;
    repo.link(&note, "mentions", &row, json!({}));

    repo.ingest(&old(second.clone()));
    let mention = [["trim keeps tabs", "mentions", v2.as_str()].map(String::from)];
    assert_eq!(repo.graph().links, mention);
    // `run` still calls 1.0.0, as far as its own index says. Only 2.0.0 is
    // found where the code is.
    let calls = |of: &String| {
        repo.graph()
            .edges
            .iter()
            .any(|e| e[0] == RUN && e[2] == *of)
    };
    assert!(calls(&v1));
    let place = |symbol: &str| repo.entity(symbol).unwrap().data["def_path"].clone();
    assert_eq!(
        (place(&v1), place(&v2)),
        (json!(null), json!("old/src/text.rs"))
    );
    let found = repo
        .db
        .resolve_entity_alias("trim", &["file:old/src/text.rs"]);
    assert_eq!(found.unwrap(), Some(v2.clone()));

    repo.ingest(&user(&v2));
    assert!(repo.entity(&v1).is_none());
    let fresh = Repo::new();
    let old = |document| index("rust-analyzer", fresh.dir.path(), "old", vec![document]);
    fresh.ingest(&old(second));
    let calls_v2 = doc("src/main.rs", vec![def(RUN, 1, &[&v2])]);
    fresh.ingest(&fresh.root(vec![calls_v2]));
    let mut graph = repo.graph();
    graph.links.clear();
    graph.assert_is(&fresh.graph(), "");
}

#[test]
fn an_edge_that_is_stated_now_replaces_every_inferred_copy() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    let [run, config] = [RUN, CONFIG].map(|s| repo.entity(s).unwrap().id);
    // A copy of an inferred edge, and one that someone else inferred.
    let copy = json!({"confidence": "heuristic", "scip_source": "rust:."});
    repo.link(&run, "references", &config, copy);
    repo.link(&run, "references", &config, json!({"by": "agent"}));

    let mut stated = app();
    stated[0].symbols[0].relationships = vec![proto::Relationship {
        symbol: CONFIG.into(),
        is_reference: true,
        ..Default::default()
    }];
    let report = repo.ingest(&repo.root(stated.clone()));
    assert_eq!((report.edges_added, report.edges_removed), (1, 2));
    // Stated and named in the body: one edge, counted once.
    assert_eq!(report.references_edges, 2);
    let graph = repo.graph();
    assert_eq!(graph.links.len(), 1);
    let fresh = Repo::new();
    fresh.ingest(&fresh.root(stated));
    assert_eq!(graph.edges, fresh.graph().edges);
}

#[test]
fn an_older_ingests_graph_is_cleaned() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    repo.forget_sources();
    // What it also stored: numbered variables, and edges to anything named.
    let old = json!({"confidence": "heuristic", "scip_grounded": true});
    let run = repo.entity(RUN).unwrap().id;
    let note = repo.note("a note that names local 4");
    for symbol in ["local 4", "rust-analyzer cargo core 1.0 string/String#"] {
        let entity = json!({"name": symbol, "canonical_id": symbol, "source_text": "scip"});
        let row = repo.db.insert("_entities", entity).unwrap().id;
        let alias = json!({"alias": symbol, "scope": "global", "canonical_id": symbol});
        repo.db.insert("_scip_aliases", alias).unwrap();
        repo.link(&run, "calls", &row, old.clone());
        if symbol == "local 4" {
            repo.link(&note, "mentions", &row, json!({}));
        }
    }
    let login = repo.entity(LOGIN).unwrap().id;
    repo.link(&note, "mentions", &login, json!({}));
    // On Windows, files by the path the indexer wrote.
    let [main, auth] = ["src\\main.rs", "src\\auth.rs"].map(|path| {
        let stub = json!({"path": path, "_scip_stub": true});
        repo.db.insert("_idx_files", stub).unwrap().id
    });
    repo.link(&run, "defined_in", &main, old.clone());
    repo.link(&main, "imports", &auth, old);

    let report = repo.ingest(&repo.root(app()));
    assert_eq!(report.entities_removed, 1, "not the one a memory names");
    let graph = repo.graph();
    let mention = |of| ["a note that names local 4", "mentions", of].map(String::from);
    assert_eq!(graph.links, ["local 4", LOGIN].map(mention));
    let fresh = Repo::new();
    fresh.ingest(&fresh.root(app()));
    graph
        .without_symbols_kept_for_links()
        .assert_is(&fresh.graph(), "");
}

/// Every document has a `local 4`, and it is another one in the next index.
#[test]
fn a_numbered_variable_of_an_older_ingest_is_only_kept_for_its_memory() {
    let repo = Repo::new();
    let mut documents = app();
    documents[0].occurrences.extend(def("local 4", 3, &[]));
    documents[0].symbols.push(proto::SymbolInformation {
        symbol: "local 4".into(),
        ..Default::default()
    });
    repo.ingest(&repo.root(documents.clone()));
    repo.forget_sources();
    let login = repo.entity(LOGIN).unwrap().id;
    let made = || json!({"confidence": "direct", "scip_grounded": true});
    let rows = [("src/main.rs", "one"), ("src/auth.rs", "two")].map(|(path, note)| {
        let entity = json!({
            "name": "retry",
            "canonical_id": "local 4",
            "source_text": "scip",
            "entity_type": {"code_symbol": {"lang_hint": "rust"}},
            "def_path": path,
        });
        let row = repo.db.insert("_entities", entity).unwrap().id;
        for scope in ["global", "lang:rust", &format!("file:{path}")] {
            let alias = json!({"alias": "retry", "scope": scope, "canonical_id": "local 4"});
            repo.db.insert("_scip_aliases", alias).unwrap();
        }
        let mut files = repo.db.list("_idx_files").unwrap();
        files.retain(|file| file.data["path"] == path);
        // The indexer can have removed a file with all edges to it.
        if path == "src/main.rs" {
            repo.link(&row, "defined_in", &files[0].id, made());
        }
        repo.link(&row, "calls", &login, made());
        let note = repo.note(note);
        repo.link(&note, "mentions", &row, json!({}));
        (row, note)
    });

    let next = repo.root(at_version(documents, "0.2.0"));
    repo.ingest(&next);
    for (row, note) in rows {
        let data = repo.db.get(&row).unwrap().unwrap().data;
        assert_eq!(data.get("def_path"), None);
        assert_eq!(data["entity_type"]["code_symbol"]["lang_hint"], json!(null));
        let links = repo.graph.inner.edges(note, None, Direction::Out).unwrap();
        assert!(links.len() == 1 && links[0].to == row, "each its own");
    }
    let mut aliases = repo.graph().aliases;
    aliases.retain(|alias| alias.0 == "local 4");
    assert_eq!(aliases.len(), 2, "one of each");
    assert!(aliases.iter().all(|a| a.1.contains("\"global\"")));
    // Its call did not count as one of another project, which would still
    // need the version before.
    let next_login = LOGIN.replace("0.1.0", "0.2.0");
    assert_eq!(repo.entity(&next_login).unwrap().id, login);
    let before = repo.everything();
    repo.ingest(&next);
    assert_eq!(repo.everything(), before);

    // Without another ingest, they go once every language was looked at: they
    // do not say which is theirs.
    let row = json!({"name": "x", "canonical_id": "local 9", "source_text": "scip"});
    let row = repo.db.insert("_entities", row).unwrap().id;
    repo.link(&row, "calls", &login, made());
    let every = |source: EdgeSource| source == EdgeSource::Unrecorded(None);
    let removed = remove_sources(&repo.db, &every, false).unwrap();
    assert_eq!((removed.edges_removed, removed.entities_removed), (1, 1));
    assert_eq!(repo.everything(), before);
}

/// A file that only imports from others is as good a sign of its project.
#[test]
fn a_project_with_only_a_file_of_imports_left_is_not_gone() {
    let repo = Repo::new();
    let show = "scip-typescript npm web 1.0.0 `old.ts`/show().";
    let mut imports = doc("index.ts", vec![]);
    let import = occurrence(show, 1, symbol_role::IMPORT);
    imports.occurrences.push(import);
    let documents = vec![imports, doc("old.ts", vec![def(show, 1, &[])])];
    let web = index("scip-typescript", repo.dir.path(), "old", documents);
    assert_eq!(repo.ingest(&web).imports_edges, 1);
    let missing = missing_projects(&repo.db).unwrap();
    assert_eq!(missing, BTreeSet::from(["typescript:old".to_string()]));
    std::fs::write(repo.dir.path().join("old/index.ts"), "").unwrap();
    assert!(missing_projects(&repo.db).unwrap().is_empty());
}

#[test]
fn edges_end_at_the_indexers_row_for_a_file() {
    // Whichever of the two was there first.
    for stub_first in [false, true] {
        let repo = Repo::new();
        let mut rows = [
            json!({"path": "src/main.rs", "_scip_stub": true}),
            json!({"path": "src/main.rs", "content_hash": "abc"}),
        ];
        if !stub_first {
            rows.reverse();
        }
        for row in rows {
            repo.db.insert("_idx_files", row).unwrap();
        }
        repo.ingest(&repo.root(app()));
        // With an edge on it, as before the indexer had a row.
        let files = repo.db.list("_idx_files").unwrap();
        let stub = files.iter().find(|f| f.data["_scip_stub"] == true).unwrap();
        let run = repo.entity(RUN).unwrap().id;
        let made = json!({"confidence": "direct", "scip_source": "rust:."});
        repo.link(&run, "defined_in", &stub.id, made);
        // One more by the indexer, which would keep its first.
        let more = json!({"path": "src/main.rs", "content_hash": "abcd"});
        let more = repo.db.insert("_idx_files", more).unwrap().id;
        repo.ingest(&repo.root(app()));
        repo.db.delete(&more).unwrap();

        let mut files = repo.db.list("_idx_files").unwrap();
        files.retain(|f| f.data["path"] == "src/main.rs");
        assert_eq!(files.len(), 1, "stub first: {stub_first}");
        assert_eq!(files[0].data["content_hash"], "abc");
        let edges = repo.edges();
        let to: Vec<_> = edges.iter().filter(|e| e.to == files[0].id).collect();
        assert_eq!(to.len(), 1);
    }
}

#[test]
fn a_provisional_name_becomes_the_symbol_once() {
    let repo = Repo::new();
    let mut documents = app();
    documents[1].symbols[0].display_name = "login".into();
    let index = repo.root(documents);
    let both = ["provisional:1", "provisional:2"];
    let rows = both.map(|id| repo.provisional("login", id, Some("rust")));
    // A name someone gave the second one.
    let alias = |of: &str| json!({"alias": "sign in", "scope": "global", "canonical_id": of});
    repo.db.insert("_scip_aliases", alias(both[1])).unwrap();
    let report = repo.ingest(&index);
    assert_eq!(report.provisional_upgraded, 2);
    let on_login = ["login", "mentions", LOGIN].map(String::from);
    assert_eq!(repo.graph().links, [on_login.clone(), on_login.clone()]);
    assert_eq!(repo.entity(LOGIN).unwrap().id, rows[0]);
    let merged = repo.entity(both[1]).unwrap();
    assert_eq!(
        (&merged.id, &merged.data["_merged_into"]),
        (&rows[1], &json!(LOGIN))
    );
    let aliases = repo.db.list("_scip_aliases").unwrap();
    assert!(aliases.iter().any(|row| row.data == alias(LOGIN)));

    let before = repo.everything();
    let report = repo.ingest(&index);
    assert_eq!(report.provisional_upgraded, 0);
    assert_eq!(repo.everything(), before);

    // One that comes later is merged too, by an ingest that only adds, and
    // with one that has the link already.
    let later = repo.provisional("login", "provisional:3", Some("rust"));
    let note = repo.db.list("notes").unwrap().remove(0).id;
    repo.link(&note, "mentions", &later, json!({}));
    let partial = IngestOptions {
        partial: true,
        ..Default::default()
    };
    ingest_scip_opts(&repo.db, &repo.write(&index), partial).unwrap();
    assert_eq!(repo.graph().links, [0; 3].map(|_| on_login.clone()));
    assert_eq!(
        repo.entity("provisional:3").unwrap().data["_merged_into"],
        LOGIN
    );
}

/// Of a library an index only has what the project uses of it, so its symbols
/// come and go. A name that became one would go with it.
#[test]
fn a_provisional_name_does_not_become_a_symbol_of_a_library() {
    let repo = Repo::new();
    let trim = "rust-analyzer cargo text 1.0.0 trim().";
    let main = |calls: &[&str]| vec![doc("src/main.rs", vec![def(RUN, 1, calls)])];
    let row = repo.provisional("trim", "provisional:1", None);
    let mut index = repo.root(main(&[trim]));
    index.external_symbols.push(proto::SymbolInformation {
        symbol: trim.into(),
        ..Default::default()
    });
    assert_eq!(repo.ingest(&index).provisional_upgraded, 0);
    assert_ne!(repo.entity(trim).unwrap().id, row);

    repo.ingest(&repo.root(main(&[])));
    assert!(repo.entity(trim).is_none());
    let kept = repo.entity("provisional:1").unwrap();
    assert!(kept.data.get("_merged_into").is_none());
    assert_eq!(repo.graph().links, [["trim", "mentions", "provisional:1"]]);
}

#[test]
fn what_an_ingest_removes_is_in_the_audit_log() {
    let repo = Repo::new();
    repo.ingest(&repo.root(app()));
    repo.db.set_audit_enabled(true);
    let mut documents = app();
    documents.pop();
    let report = repo.ingest(&repo.root(documents));
    let removed = |table| repo.db.audit_log(None, None, Some(table), Some("delete"));
    assert!(report.entities_removed > 0);
    assert_eq!(removed("_entities").len(), report.entities_removed);
    assert!(!removed("_scip_aliases").is_empty());
}

// ── Anything at all ─────────────────────────────────────────────────

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }
}

/// The projects of the random test: tool, directory, package.
const PROJECTS: [(&str, &str, &str); 3] = [
    ("rust-analyzer", "", "rust-analyzer cargo app"),
    ("scip-python", "py", "scip-python python tool"),
    // Another checkout of the first one's package.
    ("rust-analyzer", "old", "rust-analyzer cargo app"),
];

/// Any symbol a document of `package` at `version` may name.
fn any_symbol(rng: &mut Rng, package: &str, version: usize) -> String {
    let n = rng.below(6);
    let own = format!("{package} {version}.0");
    match rng.below(9) {
        0..=2 => format!("{own} m/f{n}()."),
        3 => format!("{own} m/T{n}#"),
        4 => format!("{own} m/T{n}#field."),
        5 => format!("{own} m{n}/"),
        // The Python project calls the other one, and is not always up to
        // date with it.
        6 if package.starts_with("scip-python") => {
            let version = 1 + rng.below(3);
            format!("{} {version}.0 m/f{n}().", PROJECTS[0].2)
        }
        6 => format!("rust-analyzer cargo core 1.0 std/f{n}()."),
        7 => format!("rust-analyzer cargo core 1.0 std/T{n}#"),
        _ => format!("local {n}"),
    }
}

fn any_index(rng: &mut Rng, repo: &Path, project: usize, version: usize) -> proto::Index {
    let (tool, dir, package) = PROJECTS[project];
    let mut defined = BTreeSet::new();
    let mut documents: Vec<proto::Document> = Vec::new();
    for file in 0..1 + rng.below(4) {
        let mut definitions = Vec::new();
        for place in 0..rng.below(5) {
            let symbol = any_symbol(rng, package, version);
            let own = symbol.starts_with(package) || symbol.starts_with("local ");
            if !own || !defined.insert(symbol.clone()) {
                continue;
            }
            let names: Vec<String> = (0..rng.below(5))
                .map(|_| any_symbol(rng, package, version))
                .collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let line = (10 * place + rng.below(2)) as i32;
            definitions.push(def(&symbol, line, &names));
        }
        let mut document = doc(&format!("src/{file}.rs"), definitions);
        for _ in 0..rng.below(3) {
            let symbol = any_symbol(rng, package, version);
            let import = occurrence(&symbol, 90, symbol_role::IMPORT);
            document.occurrences.push(import);
        }
        for i in 0..document.symbols.len() {
            if rng.below(4) == 0 {
                document.symbols[i].relationships.push(proto::Relationship {
                    symbol: any_symbol(rng, package, version),
                    is_reference: rng.below(2) == 0,
                    is_implementation: rng.below(2) == 0,
                    ..Default::default()
                });
            }
        }
        documents.push(document);
    }
    index(tool, repo, dir, documents)
}

/// A symbol without its version.
fn unversioned(symbol: &str) -> String {
    let mut fields: Vec<&str> = symbol.splitn(5, ' ').collect();
    if fields.len() == 5 {
        fields.remove(3);
    }
    fields.join(" ")
}

#[test]
fn any_history_ends_in_the_graph_of_the_last_indexes() {
    // More of them by hand: `AXIL_TEST_SEEDS=300`.
    let seeds: u64 = std::env::var("AXIL_TEST_SEEDS").map_or(12, |n| n.parse().unwrap());
    let mut interrupted = 0;
    for seed in 1..=seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let repo = Repo::new();
        let mut last: BTreeMap<usize, proto::Index> = BTreeMap::new();
        let mut versions = [1, 1, 7];
        let mut linked: Vec<(String, String)> = Vec::new();
        let mut had_unsourced = false;
        let mut removed: BTreeSet<usize> = BTreeSet::new();
        let source = |project: usize| {
            let (tool, dir, _) = PROJECTS[project];
            let language = if tool == "scip-python" {
                "python"
            } else {
                "rust"
            };
            format!("{language}:{}", if dir.is_empty() { "." } else { dir })
        };
        let remove = |project: usize| {
            let source = source(project);
            let gone = |of: EdgeSource| of == EdgeSource::Project(&source);
            remove_sources(&repo.db, &gone, false).map(|_| ())
        };
        for step in 0..8 {
            let project = rng.below(PROJECTS.len());
            if last.contains_key(&project) && rng.below(6) == 0 {
                // It is deleted from the repository.
                repo.graph.fail_after(rng.below(4), rng.below(2) == 0);
                interrupted += u64::from(remove(project).is_err());
                repo.graph.fail_no_more();
                last.remove(&project);
                removed.insert(project);
                continue;
            }
            removed.remove(&project);
            if rng.below(3) == 0 {
                versions[project] += 1;
            }
            let version = versions[project];
            let index = any_index(&mut rng, repo.dir.path(), project, version);
            let partial = rng.below(6) == 0;
            // Sometimes the write after the first few fails, half done or
            // just done.
            if partial || rng.below(2) == 0 {
                let options = IngestOptions {
                    partial,
                    ..Default::default()
                };
                repo.graph.fail_after(rng.below(6), rng.below(2) == 0);
                let result = ingest_scip_opts(&repo.db, &repo.write(&index), options);
                interrupted += u64::from(result.is_err());
                repo.graph.fail_no_more();
            } else {
                repo.ingest(&index);
            }
            if partial {
                last.entry(project).or_insert(index);
            } else {
                last.insert(project, index);
            }

            if rng.below(3) == 0 {
                repo.forget_sources();
                had_unsourced = true;
            }
            let rows = repo.db.list("_entities").unwrap();
            if !rows.is_empty() && rng.below(2) == 0 {
                let row = rng.pick(&rows);
                let symbol = row.data["canonical_id"].as_str().unwrap().to_string();
                let note = format!("note {step}");
                repo.link(&repo.note(&note), "mentions", &row.id, json!({}));
                linked.push((note, unversioned(&symbol)));
            }
        }

        // Every project is ingested once more, as a refresh does. Which
        // project an edge of an older version is from can't always be told,
        // so those that remain are dropped the way a refresh drops them.
        let fresh = Repo::new();
        for project in removed {
            remove(project).unwrap();
        }
        for index in last.values() {
            repo.ingest(index);
            let mut index = index.clone();
            let metadata = index.metadata.as_mut().unwrap();
            metadata.project_root = metadata.project_root.replace(
                &repo.dir.path().display().to_string(),
                &fresh.dir.path().display().to_string(),
            );
            fresh.ingest(&index);
        }
        if had_unsourced {
            let unrecorded = |source: EdgeSource| matches!(source, EdgeSource::Unrecorded(_));
            remove_sources(&repo.db, &unrecorded, false).unwrap();
            for index in last.values() {
                repo.ingest(index);
            }
        }

        let graph = repo.graph();
        let mut links: Vec<(String, String)> = graph
            .links
            .iter()
            .map(|[note, _, symbol]| (note.clone(), unversioned(symbol)))
            .collect();
        // None is lost. One can be there twice: a kill after a link was
        // copied to the current version's row leaves the one on the row
        // before, which the other checkout may then take over.
        links.sort();
        links.dedup();
        linked.sort();
        assert_eq!(links, linked, "seed {seed}: the links of memories");
        // Each is on the current version, if there is one.
        let current: BTreeSet<&String> = last
            .values()
            .flat_map(|index| &index.documents)
            .flat_map(|doc| &doc.symbols)
            .map(|info| &info.symbol)
            .collect();
        let names: BTreeSet<String> = current.iter().map(|s| unversioned(s)).collect();
        for [note, _, symbol] in &graph.links {
            assert!(
                current.contains(symbol) || !names.contains(&unversioned(symbol)),
                "seed {seed}: {note} is on {symbol}, which is not the current version"
            );
        }
        graph
            .without_symbols_kept_for_links()
            .assert_is(&fresh.graph(), &format!("seed {seed}"));
        // And there it stays.
        let before = repo.everything();
        for index in last.values() {
            repo.ingest(index);
        }
        let after = repo.everything();
        let gone: Vec<_> = before.iter().filter(|x| !after.contains(x)).collect();
        let new: Vec<_> = after.iter().filter(|x| !before.contains(x)).collect();
        assert_eq!((gone, new), (vec![], vec![]), "seed {seed}");
    }
    assert!(
        interrupted > seeds,
        "only {interrupted} ingests were interrupted"
    );
}
