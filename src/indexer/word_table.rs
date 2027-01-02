//! The words of every place in the index, ready to be searched.
//!
//! [`word_search`](super::word_search) goes through all places there are. To read
//! the row of each and split its texts into words took 3 seconds in a project with
//! 200,000 of them, and a prompt can't wait so long. So an index run also stores
//! what that search needs, one row for a file, and of the other rows only those of
//! the best hits are read.
//!
//! The first row tells which run wrote the others. If it isn't the one that wrote
//! the index, such as one of an older version, they don't count, and a search makes
//! them anew for itself.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde_json::{json, Value};

use super::indexer::{rows_of_files, TABLE_PROJECT};
use super::word_search::each_word;
use super::{ProxyKind, TABLE_CODE_PROXIES};
use crate::{Axil, Record, RecordId};

pub(super) const TABLE_WORDS: &str = "_idx_words";

/// Of the rows here. To be raised when they are written in another way, and when
/// [`each_word`] gives other words.
const FORMAT: u64 = 1;

/// Of more places than this, a search doesn't make the rows for itself: that takes
/// longer than a prompt can wait (11,000 took about a quarter of a second on a
/// desktop PC).
const MAX_WITHOUT_ROWS: usize = 40_000;

/// A function, a type, a whole file or a part of a document.
pub(super) struct Place<'a> {
    /// Of its row in the index.
    pub id: &'a str,
    pub path: &'a str,
    /// Empty for a whole file.
    pub symbol: &'a str,
    /// The line it begins in, or 0.
    pub line: usize,
    /// Whether it is a function or type.
    pub is_symbol: bool,
    /// The numbers of the words in its name.
    name: &'a str,
    /// The numbers of the words in its signature and comment.
    text: &'a str,
}

/// The places of a file, and the words they have.
struct File<'a> {
    /// Separated by spaces. A word's number is how many stand before it.
    words: &'a str,
    /// The numbers of the words in its path.
    path: &'a str,
    places: Range<usize>,
}

/// The rows of this table, stored or not.
pub(super) struct WordTable {
    project: String,
    rows: Vec<Record>,
}

/// All places of a [`WordTable`].
pub(super) struct Places<'a> {
    files: Vec<File<'a>>,
    all: Vec<Place<'a>>,
}

impl WordTable {
    /// The words of what `db` has now, or `None` if it would take too long.
    pub(super) fn read(db: &Axil) -> crate::Result<Option<Self>> {
        if is_current(db)? {
            let mut rows = db.list(TABLE_WORDS)?;
            // Another thread can have begun to write them anew.
            if rows
                .first()
                .is_some_and(|about| about.data.get("run").is_some())
            {
                let about = rows.remove(0);
                let project = text_of(&about, "project").to_string();
                return Ok(Some(Self { project, rows }));
            }
        }
        if db.count(TABLE_CODE_PROXIES)? > MAX_WITHOUT_ROWS {
            return Ok(None);
        }
        Ok(Some(Self::of(&db.list(TABLE_CODE_PROXIES)?)))
    }

    /// The words of `proxies`.
    pub(super) fn of(proxies: &[Record]) -> Self {
        let rows = by_file(proxies).into_iter();
        Self {
            project: proxies.first().map_or("", project_of).to_string(),
            rows: rows.map(|(path, places)| row_of(path, &places)).collect(),
        }
    }

    /// The name of the project.
    pub(super) fn project(&self) -> &str {
        &self.project
    }

    /// The places in those files whose path `wanted` accepts.
    pub(super) fn places(&self, wanted: impl Fn(&str) -> bool) -> Places<'_> {
        let mut places = Places {
            files: Vec::with_capacity(self.rows.len()),
            all: Vec::new(),
        };
        for row in self.rows.iter().filter(|row| wanted(text_of(row, "path"))) {
            places.add_file(row);
        }
        places
    }
}

impl<'a> Places<'a> {
    pub(super) fn all(&self) -> &[Place<'a>] {
        &self.all
    }

    /// In how many files each of `words` stands.
    pub(super) fn files_with(&self, words: HashSet<String>) -> HashMap<String, u32> {
        let mut files: HashMap<String, u32> = words.into_iter().map(|word| (word, 0)).collect();
        for word in self.files.iter().flat_map(|file| file.words.split(' ')) {
            if let Some(files) = files.get_mut(word) {
                *files += 1;
            }
        }
        files
    }

    fn add_file(&mut self, row: &'a Record) {
        let path = text_of(row, "path");
        let mut rest = text_of(row, "places");
        let numbers_of_path = next_part(&mut rest);
        let start = self.all.len();
        while !rest.is_empty() {
            let id = next_part(&mut rest);
            let is_symbol = next_part(&mut rest) == SYMBOL;
            let line = next_part(&mut rest).parse().unwrap_or(0);
            let (name, text) = (next_part(&mut rest), next_part(&mut rest));
            // With its length before it, since it can have any character.
            let length = next_part(&mut rest).parse().unwrap_or(0);
            let (symbol, after) = rest.split_at_checked(length).unwrap_or((rest, ""));
            rest = after;
            self.all.push(Place {
                id,
                path,
                symbol,
                line,
                is_symbol,
                name,
                text,
            });
        }
        self.files.push(File {
            words: text_of(row, "words"),
            path: numbers_of_path,
            places: start..self.all.len(),
        });
    }

    /// Calls `found` for each time that one of the `asked` words stands in a place,
    /// with the number of the place, the word's number in `asked`, and 0 for the
    /// name, 1 for the path or 2 for the text. Returns how many words each place
    /// has there.
    pub(super) fn find(
        &self,
        asked: &HashMap<&str, usize>,
        mut found: impl FnMut(usize, usize, usize),
    ) -> Vec<[u32; 3]> {
        let mut lengths = vec![[0u32; 3]; self.all.len()];
        // By a word's number in the file.
        let mut asked_of: Vec<Option<usize>> = Vec::new();
        for file in &self.files {
            asked_of.clear();
            asked_of.extend(file.words.split(' ').map(|word| asked.get(word).copied()));
            let any = asked_of.iter().any(Option::is_some);
            for at in file.places.clone() {
                let place = &self.all[at];
                for (field, numbers) in [place.name, file.path, place.text].into_iter().enumerate()
                {
                    if !any {
                        lengths[at][field] = count_of(numbers);
                        continue;
                    }
                    each_number(numbers, |number| {
                        lengths[at][field] += 1;
                        if let Some(Some(i)) = asked_of.get(number) {
                            found(at, *i, field);
                        }
                    });
                }
            }
        }
        lengths
    }
}

/// The mark of a function or type in a row.
const SYMBOL: &str = "s";

/// What stands before the next space, which is taken from `rest`.
fn next_part<'a>(rest: &mut &'a str) -> &'a str {
    let (part, after) = rest.split_once(' ').unwrap_or((rest, ""));
    *rest = after;
    part
}

fn count_of(numbers: &str) -> u32 {
    match numbers {
        "" => 0,
        _ => 1 + numbers.bytes().filter(|b| *b == b',').count() as u32,
    }
}

fn each_number(numbers: &str, mut use_number: impl FnMut(usize)) {
    if numbers.is_empty() {
        return;
    }
    let mut number = 0;
    for byte in numbers.bytes() {
        if byte == b',' {
            use_number(number);
            number = 0;
        } else {
            number = number * 10 + usize::from(byte.wrapping_sub(b'0'));
        }
    }
    use_number(number);
}

/// The row of a file with these `places`.
fn row_of(path: &str, places: &[&Record]) -> Record {
    let mut words: Vec<String> = Vec::new();
    let mut numbers: HashMap<String, usize> = HashMap::new();
    let mut numbers_of = |text: &str| {
        let mut list = String::new();
        each_word(text, |word| {
            let number = numbers.get(word).copied().unwrap_or_else(|| {
                words.push(word.to_string());
                numbers.insert(word.to_string(), words.len() - 1);
                words.len() - 1
            });
            if !list.is_empty() {
                list.push(',');
            }
            list.push_str(&number.to_string());
        });
        list
    };
    let mut text = numbers_of(path) + " ";
    for place in places {
        let symbol = text_of(place, "symbol");
        // A file goes by its own name.
        let name = match symbol {
            "" => path.rsplit(['/', '\\']).next().unwrap_or(path),
            symbol => symbol,
        };
        // The first line repeats the path and the name.
        let about = text_of(place, "proxy_text").split_once('\n');
        let about = about.map_or("", |(_, about)| about);
        let kind = match text_of(place, "kind") == ProxyKind::Symbol.as_str() {
            true => SYMBOL,
            false => "-",
        };
        let line = place.data.get("line_start").and_then(Value::as_u64);
        text.push_str(&format!(
            "{} {kind} {} {} {} {} {symbol}",
            place.id,
            line.unwrap_or(0),
            numbers_of(name),
            numbers_of(about),
            symbol.len(),
        ));
    }
    let data = json!({ "path": path, "words": words.join(" "), "places": text });
    Record::new(TABLE_WORDS, data)
}

/// The proxies of each file, all in the order they have.
fn by_file(proxies: &[Record]) -> Vec<(&str, Vec<&Record>)> {
    let mut files: Vec<(&str, Vec<&Record>)> = Vec::new();
    let mut number_of: HashMap<&str, usize> = HashMap::new();
    for proxy in proxies {
        let path = text_of(proxy, "path");
        let number = *number_of.entry(path).or_insert_with(|| {
            files.push((path, Vec::new()));
            files.len() - 1
        });
        files[number].1.push(proxy);
    }
    files
}

/// Every proxy begins with "project > path".
fn project_of(proxy: &Record) -> &str {
    let text = text_of(proxy, "proxy_text");
    text.split_once(" > ").map_or("", |(project, _)| project)
}

fn text_of<'a>(record: &'a Record, key: &str) -> &'a str {
    record.data.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Whether the rows here are of the index as it is now.
pub(super) fn is_current(db: &Axil) -> crate::Result<bool> {
    let Some(about) = first(db, TABLE_WORDS)? else {
        return Ok(false);
    };
    let Some(project) = first(db, TABLE_PROJECT)? else {
        return Ok(false);
    };
    let number = |key| about.data.get(key).and_then(Value::as_u64);
    // A run that was cut off took the format of the index away.
    Ok(number("format") == Some(FORMAT)
        && number("files") == Some(db.count(TABLE_WORDS)?.saturating_sub(1) as u64)
        && number("places") == Some(db.count(TABLE_CODE_PROXIES)? as u64)
        && text_of(&about, "run") == project.id.as_str()
        && project.data.get("index_format").is_some())
}

fn first(db: &Axil, table: &str) -> crate::Result<Option<Record>> {
    Ok(db.list_with_limit(table, 1)?.into_iter().next())
}

/// Write the rows for the proxies there are now: those of the files in `changed`, or
/// all. `run` is the id of the project's row that the run writes at its end.
pub(super) fn write(
    db: &Axil,
    run: &RecordId,
    changed: Option<&HashSet<&str>>,
) -> crate::Result<()> {
    let storage = db.storage();
    // It stays the first. Nothing in it means that the others aren't through.
    let about = first(db, TABLE_WORDS)?;
    let mut about = about.unwrap_or_else(|| Record::new(TABLE_WORDS, json!({})));
    about.data = json!({});
    storage.replace_many(std::slice::from_ref(&about), false)?;

    let is_wanted = |path: &str| changed.is_none_or(|changed| changed.contains(path));
    let proxies = rows_of_files(db, TABLE_CODE_PROXIES, "path", is_wanted)?;
    let files = by_file(&proxies).into_iter();
    let rows: Vec<Record> = files.map(|(path, places)| row_of(path, &places)).collect();
    let old = rows_of_files(db, TABLE_WORDS, "path", is_wanted)?;
    let old: Vec<RecordId> = old.into_iter().map(|row| row.id).collect();
    let others = db.count(TABLE_WORDS)?.saturating_sub(1 + old.len());
    db.delete_internal_batch(&old)?;
    storage.replace_many(&rows, false)?;

    let any = first(db, TABLE_CODE_PROXIES)?;
    about.data = json!({
        "format": FORMAT,
        "run": run.as_str(),
        "places": db.count(TABLE_CODE_PROXIES)?,
        "files": others + rows.len(),
        "project": any.as_ref().map_or("", project_of),
    });
    storage.replace_many(std::slice::from_ref(&about), false)?;
    Ok(())
}

/// The run that wrote the index, if it has no rows here.
pub(super) fn run_without(db: &Axil) -> crate::Result<Option<RecordId>> {
    if db.count(TABLE_CODE_PROXIES)? == 0 || is_current(db)? {
        return Ok(None);
    }
    // Without a format it isn't through. The next one writes them.
    let project = first(db, TABLE_PROJECT)?;
    let project = project.filter(|row| row.data.get("index_format").is_some());
    Ok(project.map(|row| row.id))
}

/// Write the rows for an index that has none, or those of another run. Returns
/// whether that was so.
pub(super) fn write_if_missing(db: &Axil) -> crate::Result<bool> {
    match run_without(db)? {
        Some(run) => write(db, &run, None).map(|()| true),
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::word_search::{is_unprepared, prepare, search_by_words};
    use crate::indexer::{IndexConfig, ProjectIndexer};
    use std::fs;
    use std::path::Path;

    /// A small project with its index.
    fn shop() -> (tempfile::TempDir, Axil) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shop");
        fs::create_dir_all(root.join("docs")).unwrap();
        let add = "def add_item(cart, item):\n    \"\"\"Put an item into the cart.\"\"\"\n";
        fs::write(root.join("cart.py"), add).unwrap();
        let pay = "def pay(order):\n    \"\"\"Charge the card.\"\"\"\n";
        fs::write(root.join("pay.py"), pay).unwrap();
        let guide = "# Shop\n\nHow it works.\n\n## Before you pay: 1, 2, 3\n\nLog in.\n";
        fs::write(root.join("docs/guide.md"), guide).unwrap();
        let db = Axil::open(dir.path().join("shop.axil")).build().unwrap();
        index(&db, &root, false);
        (dir, db)
    }

    fn index(db: &Axil, root: &Path, only_changes: bool) {
        let indexer = ProjectIndexer::new(db, IndexConfig::default());
        match only_changes {
            true => indexer.index_incremental(root).unwrap(),
            false => indexer.index_full(root).unwrap(),
        };
    }

    fn rows(rows: &[Record]) -> Vec<&Value> {
        let mut rows: Vec<&Value> = rows.iter().map(|row| &row.data).collect();
        rows.sort_by_key(|row| row["path"].as_str().map(String::from));
        rows
    }

    /// Checks that the stored rows are there, and those of the index as it is.
    fn assert_in_step(db: &Axil) {
        assert!(is_current(db).unwrap());
        let stored = WordTable::read(db).unwrap().unwrap();
        let fresh = WordTable::of(&db.list(TABLE_CODE_PROXIES).unwrap());
        assert_eq!(rows(&stored.rows), rows(&fresh.rows));
        assert_eq!(stored.project(), "shop");
    }

    fn first_symbol(db: &Axil, question: &str) -> Option<String> {
        let found = search_by_words(db, question, 3).unwrap();
        found.hits.into_iter().next()?.symbol
    }

    #[test]
    fn a_place_is_read_as_it_was_written() {
        let (_dir, db) = shop();
        assert_in_step(&db);
        let words = WordTable::read(&db).unwrap().unwrap();
        let places = words.places(|_| true);
        for row in db.list(TABLE_CODE_PROXIES).unwrap() {
            let place = places.all().iter().find(|p| p.id == row.id.as_str());
            let place = place.unwrap();
            assert_eq!(place.path, text_of(&row, "path"));
            assert_eq!(place.symbol, text_of(&row, "symbol"));
            let line = row.data.get("line_start").and_then(Value::as_u64);
            assert_eq!(place.line as u64, line.unwrap_or(0));
            assert_eq!(place.is_symbol, text_of(&row, "kind") == "symbol");
        }
        let has = |symbol: &str| places.all().iter().any(|p| p.symbol.contains(symbol));
        assert!(has("add_item") && has("Before you pay: 1, 2, 3"));
        assert_eq!(words.places(|path| path == "pay.py").files.len(), 1);
    }

    #[test]
    fn the_words_follow_changed_new_and_removed_files() {
        let (dir, db) = shop();
        let root = dir.path().join("shop");
        let refund = "def refund(order):\n    \"\"\"Give the money back.\"\"\"\n";
        fs::write(root.join("pay.py"), refund).unwrap();
        fs::write(root.join("stock.py"), "def count_shelf():\n    pass\n").unwrap();
        fs::remove_file(root.join("cart.py")).unwrap();
        index(&db, &root, true);
        assert_in_step(&db);
        assert_eq!(
            first_symbol(&db, "give money back").as_deref(),
            Some("refund")
        );
        assert_eq!(
            first_symbol(&db, "count the shelf").as_deref(),
            Some("count_shelf")
        );
        assert_eq!(first_symbol(&db, "put into the cart"), None);

        index(&db, &root, true);
        assert_in_step(&db);
        index(&db, &root, false);
        assert_in_step(&db);
    }

    #[test]
    fn words_of_another_run_dont_count() {
        let (dir, db) = shop();
        let root = dir.path().join("shop");
        // An older version replaces the project's row, and knows nothing of these.
        let project = first(&db, TABLE_PROJECT).unwrap().unwrap();
        let by_older_version = |db: &Axil, data: &Value| {
            for row in db.list(TABLE_PROJECT).unwrap() {
                db.delete(&row.id).unwrap();
            }
            db.insert(TABLE_PROJECT, data.clone()).unwrap();
        };
        let mut row = db.list(TABLE_CODE_PROXIES).unwrap().into_iter();
        let mut row = row.find(|row| text_of(row, "symbol") == "pay").unwrap();
        row.data["symbol"] = json!("settle");
        let storage = db.storage();
        storage.replace_many(&[row], false).unwrap();
        by_older_version(&db, &project.data);
        assert!(!is_current(&db).unwrap());
        assert_eq!(first_symbol(&db, "settle").as_deref(), Some("settle"));

        assert!(is_unprepared(&db).unwrap());
        assert!(prepare(&db).unwrap());
        assert_in_step(&db);
        assert!(!is_unprepared(&db).unwrap());
        assert!(!prepare(&db).unwrap());

        // A run with nothing to do writes them as well.
        by_older_version(&db, &project.data);
        index(&db, &root, true);
        assert_in_step(&db);

        // One with something to do can't keep those of the other files.
        by_older_version(&db, &project.data);
        fs::write(root.join("pay.py"), "def pay_later():\n    pass\n").unwrap();
        index(&db, &root, true);
        assert_in_step(&db);
    }

    #[test]
    fn a_run_that_was_cut_off_leaves_no_words_that_count() {
        let (dir, db) = shop();
        let mut project = first(&db, TABLE_PROJECT).unwrap().unwrap().data;
        project.as_object_mut().unwrap().remove("index_format");
        let id = first(&db, TABLE_PROJECT).unwrap().unwrap().id;
        db.update(&id, project).unwrap();
        assert!(!is_current(&db).unwrap());
        // The next run writes them, so there is nothing to do before.
        assert!(!is_unprepared(&db).unwrap());
        let put = first_symbol(&db, "put an item into the cart");
        assert_eq!(put.as_deref(), Some("add_item"));
        index(&db, &dir.path().join("shop"), true);
        assert_in_step(&db);
    }

    #[test]
    fn an_empty_index_has_no_words() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("empty.axil")).build().unwrap();
        assert!(!is_unprepared(&db).unwrap());
        assert_eq!(first_symbol(&db, "anything at all"), None);
        fs::create_dir(dir.path().join("empty")).unwrap();
        index(&db, &dir.path().join("empty"), false);
        assert_eq!(first_symbol(&db, "anything at all"), None);
    }

    /// If this fails because words are told apart in another way now, raise
    /// [`FORMAT`]: the rows that are stored have them as they were.
    #[test]
    fn the_stored_words_are_those_of_this_format() {
        let mut words = Vec::new();
        let text = "HTTPRequest2 getUserById parse_config queries running classes Größe привет";
        each_word(text, |word| words.push(word.to_string()));
        let of_format_1 = [
            "http",
            "request",
            "get",
            "user",
            "by",
            "id",
            "pars",
            "config",
            "query",
            "run",
            "class",
            "größe",
            "привет",
        ];
        assert_eq!(words, of_format_1);
        assert_eq!(FORMAT, 1);
    }
}
