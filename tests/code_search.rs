//! What the code index holds, and what a search in it answers: private
//! functions by their words, no data files, and an honest "no such name".

#![cfg(all(
    feature = "fts",
    feature = "graph",
    feature = "indexer",
    feature = "vector"
))]

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use axildb::fts::AxilBuilderFtsExt;
use axildb::graph::AxilBuilderGraphExt;
use axildb::indexer::recall::{search_code, CodeHits};
use axildb::indexer::word_search::{
    hints_for_prompt, hints_with_files, look_for_prompt, Hint, WHY_NAMED, WHY_WORDS,
};
use axildb::indexer::{
    check_freshness, FreshnessStatus, IndexConfig, ProjectIndexer, TABLE_CODE_PROXIES,
};
use axildb::{Axil, Direction, Record};
use serde_json::json;

thread_local! {
    /// Whether the embedder stops the program at a text that says so.
    static CUT_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct OneVector;

impl axildb::TextEmbedder for OneVector {
    fn embed(&self, text: &str) -> axildb::Result<Vec<f32>> {
        if text.contains("Refuse this one") {
            return Err(axildb::AxilError::InvalidQuery("refused".into()));
        }
        if CUT_OFF.with(|cut_off| cut_off.get()) && text.contains("Cut off here") {
            panic!("the run is cut off");
        }
        Ok(vec![1.0, text.len() as f32 / 1000.0, 0.0, 1.0])
    }
}

fn temp_db() -> (Axil, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let vector = axildb::vector::VectorEngine::open(&path, 4).unwrap();
    let db = Axil::open(&path)
        .with_vector_index(Box::new(vector))
        .with_embedder(Box::new(OneVector))
        .with_graph_engine()
        .unwrap()
        .with_fts_engine()
        .unwrap()
        .build()
        .unwrap();
    (db, dir)
}

const LIB: &str = "//! Orders.

/// Take an order.
pub fn accept_order(id: u64) -> bool {
    check_stock_level(id, |n| n > 0)
}

/// Whether the shelf still has enough.
fn check_stock_level(id: u64, enough: impl Fn(u64) -> bool) -> bool {
    enough(id)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shelf_runs_empty() {}
}
";

fn project() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n",
    );
    write(root.path(), "src/lib.rs", LIB);
    root
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn index(db: &Axil, root: &Path) {
    ProjectIndexer::new(db, IndexConfig::default())
        .index_incremental(root)
        .unwrap();
}

fn proxies(db: &Axil) -> Vec<Record> {
    db.list(TABLE_CODE_PROXIES).unwrap()
}

fn proxy(db: &Axil, symbol: &str) -> Record {
    let of_symbol = |r: &Record| r.data.get("symbol") == Some(&json!(symbol));
    proxies(db)
        .into_iter()
        .find(of_symbol)
        .unwrap_or_else(|| panic!("no proxy for {symbol}"))
}

fn symbols(found: &CodeHits) -> Vec<&str> {
    found
        .hits
        .iter()
        .filter_map(|r| r.symbol.as_deref())
        .collect()
}

#[test]
fn a_private_function_is_found_by_name_and_has_no_vector() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());

    let found = search_code(&db, "check_stock_level", 5).unwrap();
    assert!(!found.unknown_name);
    assert_eq!(symbols(&found)[0], "check_stock_level");
    let found = search_code(&db, "shelf still has enough", 5).unwrap();
    assert!(symbols(&found).contains(&"check_stock_level"));

    let has_vector = |symbol| db.get_vector(&proxy(&db, symbol).id).unwrap().is_some();
    assert!(has_vector("accept_order"));
    assert!(!has_vector("check_stock_level"));
    // The tests of the crate are not part of it.
    let test = |r: &Record| r.data.get("symbol") == Some(&json!("shelf_runs_empty"));
    assert!(!proxies(&db).iter().any(test));
}

#[test]
fn many_private_functions_all_get_their_full_text() {
    let (db, _dir) = temp_db();
    let root = project();
    let name = |i: usize| {
        format!(
            "shelf_{}",
            ["ab", "cd", "ef", "gh"][i % 4].repeat(1 + i / 4)
        )
    };
    let source: String = (0..80)
        .map(|i| format!("fn {}() {{}}\n", name(i)))
        .collect();
    write(root.path(), "src/shelves.rs", &source);
    index(&db, root.path());

    let lost: Vec<String> = (0..80)
        .map(name)
        .filter(|name| search_code(&db, name, 5).unwrap().unknown_name)
        .collect();
    assert_eq!(lost, Vec::<String>::new());
}

/// `many` files with a public function each; the one of number `at` has `doc`.
fn shelves(root: &Path, many: usize, at: usize, doc: &str) {
    for i in 0..many {
        let doc = if i == at {
            doc
        } else {
            "Counts what is there."
        };
        let code = format!("/// {doc}\npub fn shelf_{i:03}() {{}}\n");
        write(root, &format!("src/shelf_{i:03}.rs"), &code);
    }
}

fn without_vector(db: &Axil) -> Vec<String> {
    let mut without = Vec::new();
    for row in proxies(db) {
        if row.data["symbol"].is_string() && db.get_vector(&row.id).unwrap().is_none() {
            without.push(row.data["symbol"].as_str().unwrap().to_string());
        }
    }
    without.sort();
    without
}

#[test]
fn a_text_the_model_refuses_costs_no_other_its_vector() {
    let (db, _dir) = temp_db();
    let root = project();
    shelves(root.path(), 50, 20, "Refuse this one.");
    index(&db, root.path());
    assert_eq!(without_vector(&db), ["check_stock_level", "shelf_020"]);
    // Every function hangs on its file, whichever write they came with.
    for row in proxies(&db) {
        let edges = db.edges(&row.id, None, Direction::Both).unwrap();
        assert!(
            !edges.is_empty() || row.data["path"] == "Cargo.toml",
            "{row:?}"
        );
    }
}

#[test]
fn a_run_that_was_cut_off_is_made_good_by_the_next() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    shelves(root.path(), 100, 70, "Cut off here.");
    CUT_OFF.with(|cut_off| cut_off.set(true));
    let run = std::panic::AssertUnwindSafe(|| index(&db, root.path()));
    assert!(std::panic::catch_unwind(run).is_err());
    CUT_OFF.with(|cut_off| cut_off.set(false));
    let of_shelves = || {
        let symbol = |r: &Record| r.data["symbol"].as_str().unwrap_or("").to_string();
        let symbols = proxies(&db).iter().map(symbol).collect::<Vec<_>>();
        symbols.iter().filter(|s| s.starts_with("shelf_")).count()
    };
    let before = of_shelves();
    assert!(before > 0 && before < 100, "{before}");
    index(&db, root.path());
    assert_eq!(of_shelves(), 100);
    assert_eq!(without_vector(&db), ["check_stock_level"]);
    for i in [0, 69, 70, 99] {
        let name = format!("shelf_{i:03}");
        assert!(!search_code(&db, &name, 5).unwrap().unknown_name, "{name}");
    }
}

#[test]
fn a_run_adds_no_edge_a_second_time() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    // From the file to each function, and between the public ones.
    let edges = || {
        let mut all = Vec::new();
        for row in proxies(&db) {
            let of_row = db.edges(&row.id, None, Direction::Out).unwrap();
            all.extend(of_row.into_iter().map(|e| (e.edge_type, e.from, e.to)));
        }
        all.sort_by_key(|edge| format!("{edge:?}"));
        all
    };
    let first = edges();
    assert!(!first.is_empty());
    // The functions stay, a line further down.
    write(root.path(), "src/lib.rs", &format!("//! Shop.\n{LIB}"));
    index(&db, root.path());
    assert_eq!(edges(), first);
    let public = LIB.replace("\nfn check_stock_level", "\npub fn check_stock_level");
    write(root.path(), "src/lib.rs", &public);
    index(&db, root.path());
    let mut distinct = edges();
    distinct.dedup();
    assert_eq!(distinct, edges());
    assert!(distinct.len() > first.len());
}

#[test]
fn a_missing_vector_of_a_private_function_is_not_a_problem_to_heal() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    assert_eq!(db.reembed_missing_internal().unwrap().0, 0);
    let id = proxy(&db, "check_stock_level").id;
    assert!(db.get_vector(&id).unwrap().is_none());
}

#[test]
fn a_function_gets_its_vector_when_it_becomes_public_and_loses_it_again() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    let has_vector = || {
        let id = proxy(&db, "check_stock_level").id;
        db.get_vector(&id).unwrap().is_some()
    };
    assert!(!has_vector());

    let public = LIB.replace("\nfn check_stock_level", "\npub fn check_stock_level");
    write(root.path(), "src/lib.rs", &public);
    index(&db, root.path());
    assert!(has_vector());

    write(root.path(), "src/lib.rs", LIB);
    index(&db, root.path());
    assert!(!has_vector());
}

#[test]
fn an_index_of_an_older_version_is_built_again() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());

    // What an older version left: no format, and no private function.
    db.delete(&proxy(&db, "check_stock_level").id).unwrap();
    let project = db.list("_idx_project").unwrap().remove(0);
    let mut data = project.data.clone();
    data.as_object_mut().unwrap().remove("index_format");
    db.update(&project.id, data).unwrap();

    index(&db, root.path());
    proxy(&db, "check_stock_level");
    assert_eq!(db.list("_idx_project").unwrap().len(), 1);
}

#[test]
fn a_run_after_one_that_lost_texts_brings_them_back() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    // As 4.2.0 left most entries: the row is there, its text isn't.
    let rows = proxies(&db);
    let lost: Vec<_> = rows.iter().map(|r| (&r.id, "")).collect();
    for field in [
        "proxy_text",
        "path",
        "symbol",
        "signature",
        "breadcrumb",
        "canonical_id",
    ] {
        db.index_text_batch(field, &lost).unwrap();
    }
    assert!(
        search_code(&db, "check_stock_level", 5)
            .unwrap()
            .unknown_name
    );
    // Unchanged files are left alone, as long as the last run finished.
    index(&db, root.path());
    assert!(
        search_code(&db, "check_stock_level", 5)
            .unwrap()
            .unknown_name
    );

    let project = db.list("_idx_project").unwrap().remove(0);
    let mut data = project.data.clone();
    data.as_object_mut().unwrap().remove("index_format");
    db.update(&project.id, data).unwrap();
    index(&db, root.path());
    assert!(
        !search_code(&db, "check_stock_level", 5)
            .unwrap()
            .unknown_name
    );
    // Those of files and sections, whose rows didn't change at all, as well.
    for row in &rows {
        let path = row.data["path"].as_str().unwrap();
        let found = db.search_text(&format!("\"{path}\""), 50).unwrap();
        assert!(found.iter().any(|(r, _)| r.id == row.id), "{path}");
    }
    // And only what is meant to be searched: not the id a changed row holds.
    let hidden = proxy(&db, "check_stock_level").data["proxy_id"].clone();
    let found = db.search_text(hidden.as_str().unwrap(), 5).unwrap();
    assert!(found.is_empty());
    let ids = |rows: &[Record]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&proxies(&db)), ids(&rows), "unchanged rows stay");
}

#[test]
fn functions_with_the_same_name_in_one_file_each_keep_their_entry() {
    const TWO: &str = "pub struct Shelf<T>(T);\nimpl Shelf<u8> {\n    pub fn label(&self) -> u8 {\n        1\n    }\n}\n\nimpl Shelf<u16> {\n    pub fn label(&self) -> u8 {\n        2\n    }\n}\n";
    let (db, _dir) = temp_db();
    let root = project();
    write(root.path(), "src/label.rs", TWO);
    index(&db, root.path());
    let lines = || {
        let labels = proxies(&db);
        let labels = labels.iter().filter(|r| r.data["symbol"] == "Shelf::label");
        let mut lines: Vec<_> = labels.map(|r| r.data["line_start"].as_u64()).collect();
        lines.sort();
        lines
    };
    assert_eq!(lines(), [Some(3), Some(9)]);
    write(root.path(), "src/label.rs", &format!("//! Labels.\n{TWO}"));
    index(&db, root.path());
    assert_eq!(lines(), [Some(4), Some(10)]);

    // An older version gave both the same id, and kept only one up to date.
    let labels = proxies(&db);
    let mut labels = labels.iter().filter(|r| r.data["symbol"] == "Shelf::label");
    let (first, second) = (labels.next().unwrap(), labels.next().unwrap());
    let mut data = second.data.clone();
    data["proxy_id"] = first.data["proxy_id"].clone();
    db.update(&second.id, data).unwrap();
    write(root.path(), "src/label.rs", TWO);
    index(&db, root.path());
    assert_eq!(lines(), [Some(3), Some(9)]);

    // The same, for two that lose their vectors with this change.
    let labels = proxies(&db);
    let mut labels = labels.iter().filter(|r| r.data["symbol"] == "Shelf::label");
    let (first, second) = (labels.next().unwrap(), labels.next().unwrap());
    let mut data = second.data.clone();
    data["proxy_id"] = first.data["proxy_id"].clone();
    db.update(&second.id, data).unwrap();
    write(root.path(), "src/label.rs", &TWO.replace("pub fn", "fn"));
    index(&db, root.path());
    assert_eq!(lines(), [Some(3), Some(9)]);
}

/// Stops a run after its longest part.
struct Interrupted;

impl axildb::indexer::IndexProgress for Interrupted {
    fn phase(&self, name: &str) {
        if name == "dependencies" {
            panic!("interrupted");
        }
    }
}

#[test]
fn a_first_run_that_was_cut_short_is_gone_on_with() {
    let (db, _dir) = temp_db();
    let root = project();
    let indexer = ProjectIndexer::new(&db, IndexConfig::default());
    let indexer = indexer.with_progress(Box::new(Interrupted));
    let run = std::panic::AssertUnwindSafe(|| indexer.index_full(root.path()));
    assert!(std::panic::catch_unwind(run).is_err());
    let done = proxies(&db);
    assert!(!done.is_empty());

    let config = IndexConfig::default();
    let state = || axildb::indexer::check_freshness(&db, root.path(), &config).status;
    assert_eq!(state(), axildb::indexer::FreshnessStatus::Stale);
    assert!(ProjectIndexer::new(&db, IndexConfig::default()).has_index());
    index(&db, root.path());
    assert_eq!(state(), axildb::indexer::FreshnessStatus::Fresh);
    let ids = |rows: &[Record]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&proxies(&db)), ids(&done), "nothing is embedded again");
}

#[test]
fn data_files_stay_out_and_settings_stay_in() {
    let (db, _dir) = temp_db();
    let root = project();
    let results = r#"{"recall_effect": {"mean": 0.7, "runs": 5}, "latency": {"p50": 3}}"#;
    write(root.path(), "benchmarks/results/run.json", results);
    write(
        root.path(),
        "web/tsconfig.json",
        r#"{"compilerOptions": {"strict": true}}"#,
    );
    write(
        root.path(),
        "settings.json",
        r#"{"editor": {"tabSize": 4}}"#,
    );
    write(root.path(), "package-lock.json", r#"{"packages": {}}"#);
    index(&db, root.path());

    let rows = proxies(&db);
    let in_index = |name: &str| {
        rows.iter()
            .any(|r| r.data.get("path").and_then(|p| p.as_str()) == Some(name))
    };
    assert!(!in_index("benchmarks/results/run.json"));
    assert!(!in_index("package-lock.json"));
    assert!(in_index("web/tsconfig.json") && in_index("settings.json"));
}

#[test]
fn a_name_that_is_not_indexed_is_reported_and_brings_no_unrelated_hits() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());

    let found = search_code(&db, "REFUND_LIMIT", 5).unwrap();
    assert!(found.unknown_name);
    assert!(found.hits.is_empty(), "{:?}", found.hits);

    // Two of its three words are in a name that exists.
    let found = search_code(&db, "check_stock_limit", 5).unwrap();
    assert!(found.unknown_name);
    assert_eq!(symbols(&found), ["check_stock_level"]);
    assert_eq!(found.hits.len(), 1);

    // Words are a topic, not a name.
    let found = search_code(&db, "refund limit of an order", 5).unwrap();
    assert!(!found.unknown_name && !found.hits.is_empty());
}

#[test]
fn a_name_with_its_type_or_module_puts_that_one_first() {
    let (db, _dir) = temp_db();
    let root = project();
    write(
        root.path(),
        "app/cart.py",
        "class Cart:\n    def total(self):\n        pass\n",
    );
    write(
        root.path(),
        "app/order.py",
        "class Order:\n    def total(self):\n        pass\n",
    );
    write(root.path(), "src/stock.rs", "fn refill() {}\n");
    write(root.path(), "src/shelf.rs", "fn refill() {}\n");
    // Public and about both words, so without its module it comes first.
    write(
        root.path(),
        "src/stock_shelf.rs",
        "/// Refill the stock shelf.\npub fn refill() {}\n",
    );
    index(&db, root.path());
    let first = &search_code(&db, "stock refill", 5).unwrap().hits[0];
    assert_eq!(first.path.as_deref(), Some("src/stock_shelf.rs"));

    for (query, symbol, path) in [
        ("Order.total", "Order.total", "app/order.py"),
        ("Cart::total", "Cart.total", "app/cart.py"),
        ("stock::refill", "refill", "src/stock.rs"),
        ("shelf::refill()", "refill", "src/shelf.rs"),
    ] {
        let found = search_code(&db, query, 5).unwrap();
        assert!(!found.unknown_name, "{query}");
        let first = &found.hits[0];
        assert_eq!(first.symbol.as_deref(), Some(symbol), "{query}");
        assert_eq!(first.path.as_deref(), Some(path), "{query}");
    }
    // A file is no method of a type.
    for file in ["AuthService.java", "Program.cs", "App.VUE"] {
        assert!(!search_code(&db, file, 5).unwrap().unknown_name, "{file}");
    }
}

/// A project whose files were changed 10 seconds ago, so that their times say
/// whether they changed after the index run.
fn settled_project() -> tempfile::TempDir {
    let root = project();
    for name in ["Cargo.toml", "src/lib.rs"] {
        set_age(root.path(), name, 10);
    }
    root
}

fn set_age(root: &Path, name: &str, seconds: u64) {
    let time = SystemTime::now() - Duration::from_secs(seconds);
    set_time(root, name, time);
}

fn set_time(root: &Path, name: &str, time: SystemTime) {
    let file = fs::File::options().write(true).open(root.join(name));
    file.unwrap().set_modified(time).unwrap();
}

fn time_of(root: &Path, name: &str) -> SystemTime {
    fs::metadata(root.join(name)).unwrap().modified().unwrap()
}

fn freshness(db: &Axil, root: &Path) -> FreshnessStatus {
    check_freshness(db, root, &IndexConfig::default()).status
}

#[test]
fn a_file_of_the_indexed_size_and_time_is_not_read_again() {
    let (db, _dir) = temp_db();
    let root = settled_project();
    index(&db, root.path());
    assert_eq!(freshness(&db, root.path()), FreshnessStatus::Fresh);

    // Another text of the same length: only its time gives it away.
    let time = time_of(root.path(), "src/lib.rs");
    write(root.path(), "src/lib.rs", &LIB.replace("Orders", "Ordres"));
    assert_eq!(freshness(&db, root.path()), FreshnessStatus::Stale);
    set_time(root.path(), "src/lib.rs", time);
    assert_eq!(freshness(&db, root.path()), FreshnessStatus::Fresh);

    // Another length at the same time.
    write(
        root.path(),
        "src/lib.rs",
        &LIB.replace("Orders", "All orders"),
    );
    set_time(root.path(), "src/lib.rs", time);
    assert_eq!(freshness(&db, root.path()), FreshnessStatus::Stale);
}

/// Some file systems keep the time in steps of a second or two, so a second
/// change right after the index run can have the time of the first.
#[test]
fn a_change_within_the_second_of_the_index_run_is_seen() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    let time = time_of(root.path(), "src/lib.rs");
    write(root.path(), "src/lib.rs", &LIB.replace("Orders", "Ordres"));
    set_time(root.path(), "src/lib.rs", time);
    assert_eq!(freshness(&db, root.path()), FreshnessStatus::Stale);
}

/// In a large project it takes minutes to read files that aren't in memory.
#[test]
fn an_index_run_goes_by_size_and_time_too() {
    let changed = |db: &Axil, root: &Path| {
        let indexer = ProjectIndexer::new(db, IndexConfig::default());
        indexer.index_incremental(root).unwrap().changed
    };
    let (db, _dir) = temp_db();
    let root = settled_project();
    index(&db, root.path());
    let time = time_of(root.path(), "src/lib.rs");
    let other = LIB.replace("Orders", "Ordres");
    write(root.path(), "src/lib.rs", &other);
    set_time(root.path(), "src/lib.rs", time);
    assert_eq!(changed(&db, root.path()), Some(0));
    set_age(root.path(), "src/lib.rs", 5);
    assert_eq!(changed(&db, root.path()), Some(1));

    // Changed right after it was indexed: the time can be that of before.
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    let time = time_of(root.path(), "src/lib.rs");
    write(root.path(), "src/lib.rs", &other);
    set_time(root.path(), "src/lib.rs", time);
    assert_eq!(changed(&db, root.path()), Some(1));
}

/// A checkout or a formatter writes files again without a change.
#[test]
fn the_next_index_run_keeps_the_new_time_of_an_unchanged_file() {
    let (db, _dir) = temp_db();
    let root = settled_project();
    index(&db, root.path());
    let row = |db: &Axil| {
        let rows = db.list("_idx_files").unwrap();
        rows.into_iter()
            .find(|r| r.data["path"] == "src/lib.rs")
            .unwrap()
    };
    let before = row(&db);
    let hits = |db: &Axil| db.search_text("orders", 10).unwrap().len();
    let found = hits(&db);

    set_age(root.path(), "src/lib.rs", 5);
    assert_eq!(freshness(&db, root.path()), FreshnessStatus::Fresh);
    index(&db, root.path());
    let after = row(&db);
    assert_ne!(before.data["last_modified"], after.data["last_modified"]);
    assert_eq!(before.id, after.id);
    assert_eq!(before.data["content_hash"], after.data["content_hash"]);
    assert_eq!(hits(&db), found, "its text is still found");
}

#[test]
fn a_question_finds_code_by_the_words_in_its_name() {
    let (db, _dir) = temp_db();
    let root = project();
    index(&db, root.path());
    let found = search_code(&db, "how are the stock levels checked?", 5).unwrap();
    assert_eq!(symbols(&found)[0], "check_stock_level");
    assert_eq!(found.hits[0].why.as_deref(), Some(WHY_WORDS));
}

#[test]
fn a_question_in_another_language_finds_code_by_its_english_words() {
    let (db, _dir) = temp_db();
    let root = project();
    let accounts = "\
/// Whether it is long enough.
pub fn validate_password(given: &str) -> bool {
    given.len() > 9
}

/// Ends the session.
pub fn close_session(user: u64) -> u64 {
    user
}
";
    write(root.path(), "src/accounts.rs", accounts);
    index(&db, root.path());
    let first = |found: &[Hint]| found.first().and_then(|hint| hint.hit.symbol.clone());
    // "Where is the password validated?"
    for question in [
        "在哪里验证密码？",
        "パスワードはどこで検証されますか？",
        "비밀번호는 어디에서 검증합니까?",
        "วาลิเดตรหัสผ่านที่ไหน",
        "Где валидация пароля?",
        "Wo wird das Passwort validiert?",
        "Où le mot de passe est-il validé ?",
        "¿Dónde está la validación de la contraseña?",
        "Onde a senha é validada?",
    ] {
        let found = search_code(&db, question, 5).unwrap();
        assert_eq!(symbols(&found)[0], "validate_password", "{question}");
        let hints = hints_for_prompt(&db, question, 5).unwrap();
        assert_eq!(
            first(&hints).as_deref(),
            Some("validate_password"),
            "{question}"
        );
    }
    // "Thank you, looks good" is about no code in any language.
    for thanks in [
        "谢谢，看起来不错",
        "Danke, sieht gut aus",
        "Спасибо, выглядит хорошо",
    ] {
        assert_eq!(
            first(&hints_for_prompt(&db, thanks, 5).unwrap()),
            None,
            "{thanks}"
        );
    }
}

#[test]
fn beside_a_prompt_the_words_in_the_code_count_too() {
    let (db, _dir) = temp_db();
    let root = project();
    let accounts = "\
/// Whether the password is the right one.
pub fn check_password(given: &str, stored: &str) -> bool {
    let right = hash(given) == stored;
    // The hash of an old kind is upgraded while the login has the password.
    right && (is_new(stored) || save(hash(given)))
}
";
    let reset = "\
/// The number in the link of the mail.
pub fn password_link(user: u64) -> u64 {
    user
}
";
    write(root.path(), "src/accounts.rs", accounts);
    write(root.path(), "src/reset.rs", reset);
    index(&db, root.path());

    let config = IndexConfig::default();
    let names = |hints: Vec<Hint>| -> Vec<(String, bool)> {
        let name = |hint: Hint| (hint.hit.symbol.unwrap_or_default(), hint.unchanged);
        hints.into_iter().map(name).collect()
    };
    let asked =
        |prompt: &str| names(hints_with_files(&db, root.path(), &config, prompt, 5).unwrap());
    let question = "How is a password hash upgraded at login?";
    assert_eq!(asked(question)[0], ("check_password".into(), true));
    assert!(hints_for_prompt(&db, question, 5).unwrap().is_empty());

    // Of a file that changed since, the index has other lines.
    let changed = format!("use std::fmt;\n{accounts}");
    write(root.path(), "src/accounts.rs", &changed);
    assert!(asked(question)
        .iter()
        .all(|(name, _)| name != "check_password"));
    assert_eq!(
        asked("check_password()")[0],
        ("check_password".into(), false)
    );
}

#[test]
fn that_no_place_stands_out_is_known_only_of_a_prompt_about_the_code() {
    let (db, _dir) = temp_db();
    let root = project();
    for shop in 'a'..='l' {
        let code = ["load_order", "save_cart", "send_mail"]
            .map(|name| format!("pub fn {name}_{shop}() {{}}\n"))
            .concat();
        write(root.path(), &format!("src/shop_{shop}.rs"), &code);
    }
    let config = IndexConfig::default();
    let look = |prompt: &str| {
        let found = look_for_prompt(&db, Some((root.path(), &config)), prompt, 5).unwrap();
        (found.hints.len(), found.nothing_clear)
    };
    let six = "Load the order, save the cart, then send the mail twice.";
    assert_eq!(look(six), (0, false), "nothing was searched");
    index(&db, root.path());
    assert_eq!(look(six), (0, true));
    // Words that are nowhere in the project don't count.
    let five = "Load the order, save the cart, then send the pigeon to grandmother in Lisbon.";
    assert_eq!(look(five), (0, false));
    let (hints, nothing_clear) = look("Why does save_cart_c load the order and send the mail?");
    assert!(hints > 0 && !nothing_clear);
}

#[test]
fn of_several_places_with_the_written_name_the_words_say_which_is_meant() {
    let (db, _dir) = temp_db();
    let root = project();
    let of = |what: &str| {
        format!("/// Load the {what} of the shop.\npub fn load_all() -> u64 {{\n    1\n}}\n")
    };
    write(root.path(), "src/customers.rs", &of("customers"));
    write(root.path(), "src/invoices.rs", &of("invoices"));
    index(&db, root.path());
    for (what, path) in [
        ("invoices", "src/invoices.rs"),
        ("customers", "src/customers.rs"),
    ] {
        let prompt = format!("why does load_all give no {what}?");
        let hints = hints_with_files(&db, root.path(), &IndexConfig::default(), &prompt, 5);
        let hints = hints.unwrap();
        assert_eq!(hints[0].hit.path.as_deref(), Some(path), "{hints:?}");
        let same_name = |hint: &&Hint| hint.hit.symbol.as_deref() == Some("load_all");
        assert_eq!(hints.iter().filter(same_name).count(), 2, "{hints:?}");
    }

    // Of a short prompt every written name counts.
    let prompt = "do load_all and check_stock_level read the invoices?";
    let config = IndexConfig::default();
    let hints = hints_with_files(&db, root.path(), &config, prompt, 5).unwrap();
    let paths = |name: &str| -> Vec<String> {
        let of = |hint: &&Hint| hint.hit.symbol.as_deref() == Some(name);
        let path = |hint: &Hint| hint.hit.path.clone().unwrap_or_default();
        hints.iter().filter(of).map(path).collect()
    };
    assert_eq!(paths("check_stock_level").len(), 1, "{hints:?}");
    assert_eq!(paths("load_all")[0], "src/invoices.rs", "{hints:?}");
}

#[test]
fn a_place_written_in_a_short_prompt_is_shown_whatever_else_fits() {
    let (db, _dir) = temp_db();
    let root = project();
    // More places than are looked into have the other words of the prompt.
    let store = |i: usize| {
        let name = |n: usize| ["red", "blue", "green", "gold", "pink", "gray", "teal"][n % 7];
        let name = format!("{}_{}", name(i), name(i / 7));
        format!("/// Save the session cookie.\npub fn save_session_cookie_{name}() {{}}\n\n")
    };
    for i in 0..49 {
        write(root.path(), &format!("src/part{i}.rs"), &store(i));
    }
    write(
        root.path(),
        "src/one.rs",
        "pub fn get_one() -> u8 {\n    1\n}\n",
    );
    let own_path = "src/my_shop/cart.rs";
    write(root.path(), own_path, "pub fn total() -> u8 {\n    2\n}\n");
    let manifest = "[package]\nname = \"my_shop\"\nversion = \"0.1.0\"\n";
    write(root.path(), "Cargo.toml", manifest);
    index(&db, root.path());
    let config = IndexConfig::default();
    let first = |prompt: &str| -> Option<String> {
        let hints = hints_with_files(&db, root.path(), &config, prompt, 5).unwrap();
        let first = hints.into_iter().next()?.hit;
        assert_eq!(first.why.as_deref(), Some(WHY_NAMED), "{prompt}");
        first.symbol
    };
    let many = "does get_one save the session cookie?";
    assert_eq!(first(many).as_deref(), Some("get_one"));
    // A line is enough of a question, also in a folder with the project's name.
    assert_eq!(first("explain one.rs:2").as_deref(), Some("get_one"));
    let line = format!("panic at {own_path}:2");
    assert_eq!(first(&line).as_deref(), Some("total"));
}

#[test]
fn a_whole_bug_report_finds_the_function_it_is_about() {
    let (db, _dir) = temp_db();
    let root = project();
    for (i, what) in ["price", "address", "stock", "coupon", "invoice", "voucher"]
        .iter()
        .enumerate()
    {
        let code = format!(
            "/// Print the {what} on a label.\npub fn print_{what}(width: usize) -> usize {{\n    width\n}}\n"
        );
        write(root.path(), &format!("src/part{i}.rs"), &code);
    }
    let refund = "\
/// Give the money of an order back.
pub fn refund(order: u64, cents: i64) -> i64 {
    // The shipping costs stay with the shop.
    cents - shipping(order)
}

fn shipping(order: u64) -> i64 {
    order as i64
}
";
    write(root.path(), "src/refund.rs", refund);
    index(&db, root.path());
    let config = IndexConfig::default();
    let first = |prompt: &str| -> Option<(String, bool)> {
        let hints = hints_with_files(&db, root.path(), &config, prompt, 5).unwrap();
        let first = hints.into_iter().next()?.hit;
        Some((
            first.symbol.unwrap_or_default(),
            first.why.as_deref() == Some(WHY_WORDS),
        ))
    };
    let story = "Hello, since Tuesday our small team sees something strange in the evening. \
        Several customers wrote us long mails with screenshots, and nobody could explain \
        them at first. We restarted everything twice, cleared caches, updated browsers and \
        compared two laptops, without any difference between them whatsoever.";
    let environment = "Environment: Linux 6.1, Chrome 131, build 4412, region Europe west.";
    let report = |title: &str, more: &str| format!("{title}\n\n{story}\n{more}\n\n{environment}");
    // The form for a report links to a page whose headings are in every report.
    let guide = "# Issues\n\nHow to report issues.\n\n## Bugs\n\nWhere to report bugs.\n";
    write(root.path(), "CONTRIBUTING.md", guide);
    index(&db, root.path());
    let form =
        "I have read the [guide on issues](https://git.example/shop/CONTRIBUTING.md#issues). \
        Bugs that others report: none.";
    assert_eq!(first(&report("Issues and bugs", form)), None);

    let title = "Refund of an order gives the shipping costs back";
    assert_eq!(first(&report(title, "")), Some(("refund".into(), true)));
    // A story about nothing here brings nothing, whatever it ends with.
    assert_eq!(first(&report("Strange things in the evening", "")), None);
    // A line written in it says where, though no word does.
    let trace = "  at step (/srv/shop/src/refund.rs:5:9)";
    let found = first(&report("Strange things in the evening", trace));
    assert_eq!(found, Some(("refund".into(), false)));
    // An item of a list is asked for until it is done. What a form hides isn't.
    let about = |more: &str| first(&report("Strange things in the evening", more));
    let asked = Some(("print_invoice".into(), false));
    assert_eq!(about("- [ ] print_invoice ignores the width"), asked);
    assert_eq!(about("- [x] print_invoice ignores the width"), None);
    assert_eq!(about("<!-- Such as: print_invoice fails -->"), None);
}
