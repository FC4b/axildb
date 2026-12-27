//! The nodes of the code graph: what is stored, and what an index makes of it.
//!
//! A symbol is an `_entities` row plus the `_scip_aliases` rows it can be
//! found by; a file is an `_idx_files` row. Everything stored is loaded once,
//! the ingest asks for nodes by symbol or path, and the rows it creates or
//! changes are kept back until [`Nodes::flush`].

use std::collections::{HashMap, HashSet};

use crate::{Axil, EdgeInfo, Record, RecordId, Result, SCIP_ALIAS_TABLE};
use serde_json::{json, Value};

use crate::scip::reconcile::{nodes_of_others, NodesOfOthers};
use crate::scip::{display_name_from_symbol, is_node, DefLocation, SymbolMeta};
use crate::scip::{TABLE_ENTITIES, TABLE_IDX_FILES};

/// The parts of a symbol that tell its versions and its owner:
/// `<scheme> <manager> <package> <version> <descriptors>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SymbolParts<'a> {
    /// `<scheme> <manager> <package>`: whose symbol it is.
    pub package: &'a str,
    /// Everything after the version: which one of the package's symbols.
    pub descriptors: &'a str,
}

/// `None` for a symbol without these parts, such as one local to a document.
pub(crate) fn symbol_parts(symbol: &str) -> Option<SymbolParts<'_>> {
    if !is_node(symbol) {
        return None;
    }
    // A space ends a field, and two of them are a space inside one.
    let bytes = symbol.as_bytes();
    let mut ends = Vec::with_capacity(4);
    let mut at = 0;
    while at < bytes.len() && ends.len() < 4 {
        if bytes[at] == b' ' {
            if bytes.get(at + 1) == Some(&b' ') {
                at += 2;
                continue;
            }
            ends.push(at);
        }
        at += 1;
    }
    let [_, _, package_end, version_end] = ends[..] else {
        return None;
    };
    Some(SymbolParts {
        package: &symbol[..package_end],
        descriptors: &symbol[version_end + 1..],
    })
}

/// What an index says about the symbols it names, and the files it covers.
pub(crate) struct Symbols<'a> {
    /// Each described symbol.
    pub meta: &'a HashMap<String, SymbolMeta>,
    /// Where each defined symbol is defined.
    pub definitions: &'a HashMap<&'a str, DefLocation>,
    /// The symbols the index defines: the project's own.
    pub in_project: &'a HashSet<&'a str>,
    /// Every symbol the index names at all.
    pub named: &'a HashSet<&'a str>,
    /// The files the index covers, both by their path from the repository and
    /// by their path from the project, which is what earlier versions stored.
    pub documents: &'a HashSet<String>,
}

/// The fields of an entity that say where it is defined: file, first and last
/// line.
const DEFINED_AT: [&str; 3] = ["def_path", "def_line_start", "def_line_end"];

fn text<'r>(row: &'r Record, field: &str) -> Option<&'r str> {
    row.data.get(field).and_then(Value::as_str)
}

/// A row that stands for a SCIP symbol, as opposed to a word or a name found
/// in a memory's text, such as "local storage".
pub(crate) fn scip_symbol(row: &Record) -> Option<&str> {
    let symbol = text(row, "canonical_id")?;
    let scip = text(row, "source_text") == Some("scip")
        && (is_document_local(symbol) || symbol_parts(symbol).is_some());
    scip.then_some(symbol)
}

fn is_document_local(symbol: &str) -> bool {
    symbol.starts_with("local ")
}

/// A file's row that only a SCIP ingest has written so far.
pub(crate) fn is_stub(row: &Record) -> bool {
    row.data.get("_scip_stub") == Some(&Value::Bool(true))
}

/// The symbol of a row is only defined in the files `places` any more. Take
/// from the row what it says of another: where the symbol is defined, and if
/// that is nowhere, the language too. Returns whether it said so.
pub(crate) fn leave_only(row: &mut Record, places: &HashSet<&str>) -> bool {
    let mut changed = false;
    let is_right = text(row, "def_path").is_some_and(|path| places.contains(path));
    let Value::Object(row) = &mut row.data else {
        return false;
    };
    if !is_right {
        for field in DEFINED_AT {
            changed |= row.remove(field).is_some();
        }
    }
    if places.is_empty() {
        let unknown = json!({ "code_symbol": { "lang_hint": null } });
        changed |= row.insert("entity_type".to_string(), unknown.clone()) != Some(unknown);
    }
    changed
}

/// Whether an alias still holds for a symbol that is only defined in `places`:
/// if it is not for another file, or for a language although there are none.
pub(crate) fn is_of_one(alias: &Record, places: &HashSet<&str>) -> bool {
    let scope = text(alias, "scope").unwrap_or_default();
    match scope.strip_prefix("file:") {
        Some(path) => places.contains(path),
        None => scope == "global" || !places.is_empty(),
    }
}

/// A provisional entity, a name found in a memory's text, that turns out to
/// be a symbol of the index.
pub(crate) struct Upgrade {
    pub id: RecordId,
    /// The `canonical_id` it has so far.
    pub provisional: String,
    pub symbol: String,
    /// Another row stands for the symbol, and is to get what is linked to
    /// this one.
    pub is_taken: bool,
}

pub(crate) struct Nodes<'a> {
    db: &'a Axil,
    symbols: Symbols<'a>,
    /// Whether the index covers all of its project.
    complete: bool,
    /// What indexes of other projects account for.
    others: NodesOfOthers,
    /// `_entities` rows as they will be stored, by id.
    entities: HashMap<RecordId, Record>,
    /// The row that stands for each symbol.
    by_symbol: HashMap<String, RecordId>,
    /// The symbols that more than one row stands for, and for each the files
    /// that other projects define it in, by any of its rows.
    repeated: HashSet<String>,
    repeated_elsewhere: HashMap<String, HashSet<String>>,
    /// `_scip_aliases` rows by the symbol they lead to.
    aliases: HashMap<String, Vec<Record>>,
    /// `_idx_files` rows by path, and which of them only a SCIP ingest made.
    files: HashMap<String, RecordId>,
    file_paths: HashMap<RecordId, String>,
    stub_files: HashSet<RecordId>,
    /// Nodes this index asked for.
    used: HashSet<RecordId>,
    /// Rows for a symbol that another row stands for now: the same symbol
    /// twice, an earlier version of it, or a provisional one. Each with that
    /// other row.
    pub replaced: HashMap<RecordId, RecordId>,
    /// The provisional ones among them. They stay, marked with the symbol.
    merged: Vec<(RecordId, String)>,
    /// The packages the index defines symbols of.
    packages: HashSet<String>,
    /// Entity rows to write, in the order they were made or first changed.
    unwritten: Vec<RecordId>,
    is_unwritten: HashSet<RecordId>,
    unwritten_aliases: Vec<Record>,
    unwritten_files: Vec<Record>,
    outdated_aliases: Vec<RecordId>,
    created: HashSet<RecordId>,
    renamed: HashSet<RecordId>,
    upgraded: HashSet<RecordId>,
}

impl<'a> Nodes<'a> {
    /// Load what is stored, with the `upgrades` made to the rows of
    /// `_entities`.
    pub fn load(
        db: &'a Axil,
        symbols: Symbols<'a>,
        source: &str,
        complete: bool,
        mut rows: Vec<Record>,
        upgrades: Vec<Upgrade>,
    ) -> Result<Self> {
        let mut nodes = Nodes {
            db,
            packages: symbols
                .in_project
                .iter()
                .filter_map(|s| symbol_parts(s))
                .map(|parts| parts.package.to_string())
                .collect(),
            symbols,
            complete,
            others: NodesOfOthers::default(),
            entities: HashMap::new(),
            by_symbol: HashMap::new(),
            repeated: HashSet::new(),
            repeated_elsewhere: HashMap::new(),
            aliases: HashMap::new(),
            files: HashMap::new(),
            file_paths: HashMap::new(),
            stub_files: HashSet::new(),
            used: HashSet::new(),
            replaced: HashMap::new(),
            merged: Vec::new(),
            unwritten: Vec::new(),
            is_unwritten: HashSet::new(),
            unwritten_aliases: Vec::new(),
            unwritten_files: Vec::new(),
            outdated_aliases: Vec::new(),
            created: HashSet::new(),
            renamed: HashSet::new(),
            upgraded: HashSet::new(),
        };
        let becomes: HashMap<&RecordId, &str> = upgrades
            .iter()
            .filter(|upgrade| !upgrade.is_taken)
            .map(|upgrade| (&upgrade.id, upgrade.symbol.as_str()))
            .collect();
        for row in &mut rows {
            if let Some(symbol) = becomes.get(&row.id) {
                row.data["canonical_id"] = json!(symbol);
                row.data["source_text"] = json!("scip");
                nodes.upgraded.insert(row.id.clone());
                nodes.write_later(&row.id);
            }
        }
        // Of two rows for one symbol the later one counts, as it does when an
        // entity is looked up.
        let mut earlier_rows: Vec<(&str, RecordId)> = Vec::new();
        for row in &rows {
            if let Some(symbol) = text(row, "canonical_id") {
                let earlier = nodes.by_symbol.insert(symbol.to_string(), row.id.clone());
                if earlier.is_some() {
                    nodes.repeated.insert(symbol.to_string());
                }
                // What only adds leaves both as they are.
                if complete && nodes.symbols.in_project.contains(symbol) {
                    earlier_rows.extend(earlier.map(|id| (symbol, id)));
                }
            }
        }
        for (symbol, id) in earlier_rows {
            let stands_for_it = nodes.by_symbol[symbol].clone();
            nodes.replaced.insert(id, stands_for_it);
        }
        for upgrade in upgrades.iter().filter(|upgrade| upgrade.is_taken) {
            if let Some(stands_for_it) = nodes.by_symbol.get(&upgrade.symbol) {
                let merged = (upgrade.id.clone(), upgrade.symbol.clone());
                nodes
                    .replaced
                    .insert(merged.0.clone(), stands_for_it.clone());
                nodes.merged.push(merged);
            }
        }
        let symbol_of: HashMap<&str, &str> = upgrades
            .iter()
            .map(|upgrade| (upgrade.provisional.as_str(), upgrade.symbol.as_str()))
            .collect();
        for mut row in db.list(SCIP_ALIAS_TABLE)? {
            let Some(mut symbol) = text(&row, "canonical_id").map(str::to_string) else {
                continue;
            };
            if let Some(upgraded) = symbol_of.get(symbol.as_str()) {
                symbol = upgraded.to_string();
                row.data["canonical_id"] = json!(symbol);
                row.updated_at = chrono::Utc::now();
                nodes.unwritten_aliases.push(row.clone());
            }
            nodes.aliases.entry(symbol).or_default().push(row);
        }
        for row in db.list(TABLE_IDX_FILES)? {
            if is_stub(&row) {
                nodes.stub_files.insert(row.id.clone());
            }
            if let Some(path) = text(&row, "path") {
                nodes.file_paths.insert(row.id.clone(), path.to_string());
                // Of several rows for one file the indexer keeps its first,
                // before any stub. The edges belong on that one.
                let first = nodes.files.get(path);
                let is_better = |first| nodes.stub_files.contains(first) && !is_stub(&row);
                if first.is_none_or(is_better) {
                    nodes.files.insert(path.to_string(), row.id);
                }
            }
        }
        let order: Vec<RecordId> = rows.iter().map(|r| r.id.clone()).collect();
        nodes.entities = rows.into_iter().map(|r| (r.id.clone(), r)).collect();
        // Another part of the project may still be at the earlier version.
        if complete {
            let is_of_another = |edge: &EdgeInfo| nodes.is_of_another_project(edge);
            let is_known = |id: &RecordId| nodes.is_known(id);
            nodes.others = nodes_of_others(db, source, &is_of_another, &is_known)?;
            nodes.repeated_elsewhere = nodes.places_elsewhere(&nodes.repeated);
            nodes.take_over_earlier_versions(&order);
        }
        Ok(nodes)
    }

    /// A symbol's name contains its package's version, so a release makes
    /// each of them a new symbol. Let the row of the version before stand for
    /// it, with all that is linked to it: memories that mention it, and the
    /// edges that are still right.
    fn take_over_earlier_versions(&mut self, order: &[RecordId]) {
        // The project's symbols, without their versions. A second version of
        // one symbol inside one project would leave it open which is meant.
        let mut current: HashMap<SymbolParts, Option<&str>> = HashMap::new();
        for &symbol in self.symbols.in_project {
            if let Some(parts) = symbol_parts(symbol) {
                current
                    .entry(parts)
                    .and_modify(|only| *only = None)
                    .or_insert(Some(symbol));
            }
        }
        // Oldest first.
        let mut earlier: Vec<(&str, RecordId)> = Vec::new();
        for id in order {
            let Some(symbol) = scip_symbol(&self.entities[id]) else {
                continue;
            };
            if self.symbols.named.contains(symbol) {
                continue;
            }
            let of = symbol_parts(symbol).and_then(|parts| *current.get(&parts)?);
            if let Some(of) = of {
                earlier.push((of, id.clone()));
            }
        }
        // Another project in this database may still define that version: a
        // second checkout of the same package. Its rows are its own. Or it
        // only refers to it, not having been indexed since the release. Then
        // the row keeps its name for that project's edges, and only what
        // links memories to it moves on.
        earlier.retain(|(_, id)| !self.others.defined.contains_key(id));

        // The newest first: it is the likeliest to have what is still right.
        for (symbol, id) in earlier.iter().rev() {
            if !self.by_symbol.contains_key(*symbol) && !self.others.linked.contains(id) {
                self.rename(id, symbol);
            }
        }
        for (symbol, id) in earlier {
            let stands_for_it = self.entity(symbol);
            if stands_for_it != id {
                self.replaced.insert(id, stands_for_it);
            }
        }
    }

    /// The files that other projects define each of these symbols in, by any
    /// of its rows.
    fn places_elsewhere(&self, symbols: &HashSet<String>) -> HashMap<String, HashSet<String>> {
        let mut places: HashMap<String, HashSet<String>> = HashMap::new();
        if symbols.is_empty() {
            return places;
        }
        for (id, files) in &self.others.defined {
            let row = self.entities.get(id);
            let symbol = row.and_then(|row| text(row, "canonical_id"));
            if let Some(symbol) = symbol.filter(|symbol| symbols.contains(*symbol)) {
                let paths = files.iter().filter_map(|file| self.file_paths.get(file));
                let known = places.entry(symbol.to_string()).or_default();
                known.extend(paths.cloned());
            }
        }
        places
    }

    /// The project defines the symbol of this row no more. Another one may, in
    /// a file of its own.
    fn take_its_place(&mut self, id: &RecordId) {
        let files = self.others.defined.get(id).into_iter().flatten();
        let paths = files.filter_map(|file| self.file_paths.get(file));
        let places: HashSet<&str> = paths.map(String::as_str).collect();
        let row = self.entities.get_mut(id).expect("a loaded row");
        if leave_only(row, &places) {
            self.write_later(id);
        }
    }

    fn rename(&mut self, id: &RecordId, symbol: &str) {
        let row = self.entities.get_mut(id).expect("a loaded row");
        let before = text(row, "canonical_id").unwrap_or_default().to_string();
        row.data["canonical_id"] = json!(symbol);
        self.by_symbol.remove(&before);
        self.by_symbol.insert(symbol.to_string(), id.clone());
        self.write_later(id);
        self.renamed.insert(id.clone());
        if self.repeated.contains(&before) {
            // The other row keeps them. This one gets its own.
            return;
        }
        for mut alias in self.aliases.remove(&before).unwrap_or_default() {
            alias.data["canonical_id"] = json!(symbol);
            alias.updated_at = chrono::Utc::now();
            self.unwritten_aliases.push(alias.clone());
            self.aliases
                .entry(symbol.to_string())
                .or_default()
                .push(alias);
        }
    }

    fn write_later(&mut self, id: &RecordId) {
        if self.is_unwritten.insert(id.clone()) {
            self.unwritten.push(id.clone());
        }
    }

    /// The node for `symbol`, made if there is none, and brought in line with
    /// where the index says it is defined.
    pub fn entity(&mut self, symbol: &str) -> RecordId {
        if let Some(id) = self.by_symbol.get(symbol) {
            let id = id.clone();
            if self.used.insert(id.clone()) {
                self.refresh(&id, symbol);
            }
            return id;
        }
        let record = Record::new(
            TABLE_ENTITIES,
            json!({
                "name": display_name(symbol, self.symbols.meta.get(symbol)),
                "canonical_id": symbol,
                "entity_type": { "code_symbol": { "lang_hint": null } },
                "source_text": "scip",
            }),
        );
        let id = record.id.clone();
        self.by_symbol.insert(symbol.to_string(), id.clone());
        self.entities.insert(id.clone(), record);
        self.created.insert(id.clone());
        self.used.insert(id.clone());
        self.write_later(&id);
        self.refresh(&id, symbol);
        id
    }

    /// Bring what a row says about its symbol up to date: where it is defined,
    /// in which language, and the scopes its name is known in.
    fn refresh(&mut self, id: &RecordId, symbol: &str) {
        let meta = self.symbols.meta.get(symbol);
        let language = meta.and_then(|m| m.language.as_deref());
        let file = meta.and_then(|m| m.document.as_deref());
        let definition = self.symbols.definitions.get(symbol);
        // What this index doesn't say about its own project's symbol is no
        // longer so. About any other, the index of its project may know it.
        let ours = self.complete && self.symbols.in_project.contains(symbol);
        // Projects that have no name can define the same symbol, each in a
        // file of its own. This index knows nothing about the other's.
        let elsewhere = self.others.defined.get(id).into_iter().flatten();
        let elsewhere: HashSet<String> = elsewhere
            .filter_map(|file| self.file_paths.get(file).cloned())
            .collect();

        let name = display_name(symbol, meta);
        let mut fields: Vec<(&str, Option<Value>)> = Vec::new();
        if ours {
            fields.push(("name", Some(json!(name))));
        }
        let place = text(&self.entities[id], "def_path");
        if (definition.is_some() || ours) && !place.is_some_and(|p| elsewhere.contains(p)) {
            let (path, first, last) = match definition {
                Some((path, first, last)) => (Some(path), Some(first), Some(last)),
                None => (None, None, None),
            };
            let values = [
                path.map(|v| json!(v)),
                first.map(|v| json!(v)),
                last.map(|v| json!(v)),
            ];
            fields.extend(DEFINED_AT.into_iter().zip(values));
        }
        if language.is_some() || ours {
            let entity_type = json!({ "code_symbol": { "lang_hint": language } });
            fields.push(("entity_type", Some(entity_type)));
        }
        let row = self.entities.get_mut(id).expect("a known row");
        let name_before = text(row, "name").unwrap_or_default().to_string();
        if let Value::Object(row) = &mut row.data {
            let mut changed = false;
            for (field, value) in fields {
                if row.get(field) != value.as_ref() {
                    changed = true;
                    match value {
                        Some(value) => row.insert(field.to_string(), value),
                        None => row.remove(field),
                    };
                }
            }
            if changed {
                self.write_later(id);
            }
        }

        if name.is_empty() {
            return;
        }
        let mut missing: Vec<String> = [
            language.map(|language| format!("lang:{language}")),
            file.map(|file| format!("file:{file}")),
            Some("global".to_string()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let known = self.aliases.entry(symbol.to_string()).or_default();
        // Its aliases take on a new name along with the row, in one
        // transaction: afterwards nothing would show what they were for. Any
        // name but the row's own was given by someone else.
        if ours && name_before != name {
            for alias in known.iter_mut() {
                if text(alias, "alias") == Some(&name_before) {
                    alias.data["alias"] = json!(name);
                    alias.updated_at = chrono::Utc::now();
                    self.unwritten_aliases.push(alias.clone());
                }
            }
        }
        // Aliases go by the symbol, whichever of its rows the other project
        // has.
        let by_any_row = self.repeated_elsewhere.get(symbol);
        let is_elsewhere =
            |path: &str| elsewhere.contains(path) || by_any_row.is_some_and(|by| by.contains(path));
        known.retain(|alias| {
            if text(alias, "alias") != Some(&name) {
                return true;
            }
            let scope = text(alias, "scope").unwrap_or_default();
            if let Some(at) = missing.iter().position(|s| s == scope) {
                missing.remove(at);
                return true;
            }
            let outdated = match scope.strip_prefix("file:") {
                // Such as the file it was in before it moved.
                Some(path) => (file.is_some() || ours) && !is_elsewhere(path),
                None => scope.starts_with("lang:") && (language.is_some() || ours),
            };
            if outdated {
                self.outdated_aliases.push(alias.id.clone());
            }
            !outdated
        });
        for scope in missing {
            let alias = Record::new(
                SCIP_ALIAS_TABLE,
                json!({ "alias": name, "scope": scope, "canonical_id": symbol }),
            );
            self.unwritten_aliases.push(alias.clone());
            known.push(alias);
        }
    }

    /// Whether a symbol is of a package the index defines symbols of.
    fn is_ours(&self, symbol: &str) -> bool {
        symbol_parts(symbol).is_some_and(|parts| self.packages.contains(parts.package))
    }

    /// The node for a file, made if there is none. The row is only a stub,
    /// marked `_scip_stub`, until the indexer fills it in.
    ///
    /// Ask only for a file that an edge ends at: a stub without one says
    /// nothing, and no later ingest could tell whose it is.
    pub fn file(&mut self, path: &str) -> RecordId {
        if let Some(id) = self.files.get(path) {
            self.used.insert(id.clone());
            return id.clone();
        }
        let stub = Record::new(
            TABLE_IDX_FILES,
            json!({
                "path": path,
                "summary": "",
                "imports": [],
                "exports": [],
                "_scip_stub": true,
            }),
        );
        let id = stub.id.clone();
        self.unwritten_files.push(stub);
        self.files.insert(path.to_string(), id.clone());
        self.file_paths.insert(id.clone(), path.to_string());
        self.used.insert(id.clone());
        id
    }

    /// Whether this node was made from a document-local symbol, by an ingest
    /// that did not leave those out yet.
    pub fn is_local(&self, id: &RecordId) -> bool {
        let symbol = self.entities.get(id).and_then(scip_symbol);
        symbol.is_some_and(is_document_local)
    }

    pub fn is_known(&self, id: &RecordId) -> bool {
        self.entities.contains_key(id) || self.file_paths.contains_key(id)
    }

    /// Whether an edge from an index that doesn't record its project is of
    /// another one, and still right as far as can be told. One on a
    /// document-local symbol was never right.
    pub fn is_of_another_project(&self, edge: &EdgeInfo) -> bool {
        !self.is_local(&edge.from)
            && !self.is_local(&edge.to)
            && !self.is_of_this_project(&edge.from)
    }

    /// Whether an edge that doesn't record its project is of this one, by where
    /// it starts: every edge starts at a symbol or a file of its own project.
    fn is_of_this_project(&self, from: &RecordId) -> bool {
        if let Some(path) = self.file_paths.get(from) {
            return self.symbols.documents.contains(&path.replace('\\', "/"));
        }
        self.entities
            .get(from)
            .and_then(|row| text(row, "canonical_id"))
            .is_some_and(|symbol| self.is_ours(symbol))
    }

    pub fn created(&self) -> usize {
        self.created.len()
    }

    pub fn renamed(&self) -> usize {
        self.renamed.len()
    }

    /// The rows that nothing needs any more, given the nodes that keep an
    /// edge and those that lose one the ingest had made. `undefined` are those
    /// that lose the one to their file.
    ///
    /// A symbol the project no longer has can stay, for a memory or for a
    /// project that still refers to it. It gives up its place in the code,
    /// which may be another symbol's by now.
    pub fn leftovers(
        &mut self,
        linked: &HashSet<RecordId>,
        unlinked: &HashSet<RecordId>,
        undefined: &HashSet<RecordId>,
    ) -> Leftovers {
        let mut left = Leftovers::default();
        let mut gone: Vec<RecordId> = Vec::new();
        let mut removed: HashSet<&str> = HashSet::new();
        // Of the symbols with several rows, those that keep one.
        let mut repeated_and_kept: HashSet<&str> = HashSet::new();
        for (id, row) in &self.entities {
            let Some(symbol) = scip_symbol(row) else {
                continue;
            };
            let kept = self.used.contains(id) || linked.contains(id);
            if !kept && (!is_node(symbol) || self.is_ours(symbol) || unlinked.contains(id)) {
                left.entities.push(id.clone());
                removed.insert(symbol);
                continue;
            }
            if self.repeated.contains(symbol) {
                repeated_and_kept.insert(symbol);
            }
            // The package may have another name now, and not be ours by that.
            // Nor is one local to a document ever here.
            let is_not_here = (!is_node(symbol) || self.is_ours(symbol) || undefined.contains(id))
                && !self.symbols.in_project.contains(symbol);
            if is_not_here {
                gone.push(id.clone());
            }
        }
        for symbol in removed.difference(&repeated_and_kept) {
            let aliases = self.aliases.get(*symbol).into_iter().flatten();
            left.aliases.extend(aliases.map(|alias| alias.id.clone()));
        }
        // Aliases go by the symbol, whichever of its rows is not in this
        // project any more.
        let of_gone = gone
            .iter()
            .map(|id| text(&self.entities[id], "canonical_id"));
        let of_removed = removed.intersection(&repeated_and_kept).copied();
        let not_here: HashSet<String> = of_gone
            .flatten()
            .chain(of_removed)
            .filter(|symbol| !self.symbols.in_project.contains(symbol))
            .map(str::to_string)
            .collect();
        let places = self.places_elsewhere(&not_here);
        let nowhere = HashSet::new();
        for symbol in &not_here {
            let places = places.get(symbol).unwrap_or(&nowhere);
            let places: HashSet<&str> = places.iter().map(String::as_str).collect();
            let aliases = self.aliases.get(symbol).into_iter().flatten();
            let outdated = aliases.filter(|alias| !is_of_one(alias, &places));
            left.aliases.extend(outdated.map(|alias| alias.id.clone()));
        }
        for id in gone {
            self.take_its_place(&id);
        }
        left.aliases.extend(self.outdated_aliases.iter().cloned());
        left.files = unlinked
            .iter()
            .filter(|id| self.stub_files.contains(*id))
            .filter(|id| !self.used.contains(*id) && !linked.contains(*id))
            .cloned()
            .collect();
        left
    }

    /// Store the rows that were made or changed, in one transaction.
    ///
    /// Side effects mirror what `Axil::insert` does for these tables in
    /// the per-record path:
    /// - Per-record `insert` audit entries via `Axil::audit_inserts`.
    ///   Required so `axil audit-log` doesn't have a SCIP-shaped hole.
    /// - Atlas canonical-ID publish for each `_entities` row that is new or
    ///   has a new id. `run_insert_hooks` short-circuits on `_`-prefixed
    ///   tables in `Axil::insert`, so there's nothing to replay there.
    ///
    /// Failure window note: the per-record path called `audit` and
    /// `publish` immediately after each `storage.insert` succeeded. The
    /// batch path commits all rows first, then loops the post-commit
    /// side effects. If the process dies between the commit and the
    /// audit/publish loop, the local DB has the new rows while the audit
    /// log and any canonical-ID subscriber miss them. This is acceptable
    /// because:
    ///   - the audit log is durable on a best-effort basis already
    ///     (writes are unsynced unless the global `audit_enabled` flag
    ///     enforces durability),
    ///   - the `CanonicalPublisher` seam is fire-and-forget by contract
    ///     (the default has no subscriber; an external coordinator that
    ///     implements it may drop events under load), so the guarantee is
    ///     "publish may miss events" rather than "transactionally
    ///     consistent". The widened window is a coverage degradation for
    ///     SCIP ingest only, never a correctness regression for the local DB.
    pub fn flush(&mut self) -> Result<()> {
        let now = chrono::Utc::now();
        let mut rows: Vec<Record> = Vec::new();
        for id in std::mem::take(&mut self.unwritten) {
            let mut row = self.entities[&id].clone();
            if !self.created.contains(&id) {
                row.updated_at = now;
            }
            rows.push(row);
        }
        self.is_unwritten.clear();
        let entities = rows.len();
        rows.append(&mut self.unwritten_aliases);
        rows.append(&mut self.unwritten_files);
        if rows.is_empty() {
            return Ok(());
        }
        self.db.storage().insert_batch(&rows)?;
        let is_new = |row: &&Record| row.created_at == row.updated_at;
        let new: Vec<Record> = rows.iter().filter(is_new).cloned().collect();
        self.db.audit_inserts(&new);
        for row in &rows[..entities] {
            let has_new_id = [&self.created, &self.renamed, &self.upgraded]
                .iter()
                .any(|ids| ids.contains(&row.id));
            if has_new_id {
                self.db.publish_canonical_for_record(row);
            }
        }
        Ok(())
    }

    /// Mark the provisional rows that another row stands for, as
    /// `Axil::merge_entities` does. Only once nothing is linked to them any
    /// more: no ingest looks at a marked row again.
    pub fn mark_merged(&self) -> Result<()> {
        let now = chrono::Utc::now();
        let marked = self.merged.iter().map(|(id, symbol)| {
            let mut row = self.entities[id].clone();
            row.data["_merged_into"] = json!(symbol);
            row.updated_at = now;
            row
        });
        let marked: Vec<Record> = marked.collect();
        if !marked.is_empty() {
            self.db.storage().insert_batch(&marked)?;
        }
        Ok(())
    }
}

/// Rows to delete, by table.
#[derive(Debug, Default)]
pub(crate) struct Leftovers {
    pub entities: Vec<RecordId>,
    pub aliases: Vec<RecordId>,
    pub files: Vec<RecordId>,
}

fn display_name(symbol: &str, meta: Option<&SymbolMeta>) -> String {
    match meta {
        Some(meta) if !meta.display_name.is_empty() => meta.display_name.clone(),
        _ => display_name_from_symbol(symbol),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symbol_splits_into_package_version_and_descriptors() {
        let parts = |symbol| symbol_parts(symbol).map(|p| (p.package, p.descriptors));
        assert_eq!(
            parts("rust-analyzer cargo app 0.1.0 auth/login()."),
            Some(("rust-analyzer cargo app", "auth/login()."))
        );
        // Descriptors may hold spaces of their own.
        assert_eq!(
            parts("rust-analyzer cargo core https://rust.dev result/impl#[`Result<T, E>`]ok()."),
            Some((
                "rust-analyzer cargo core",
                "result/impl#[`Result<T, E>`]ok()."
            ))
        );
        assert_eq!(
            parts("scip-typescript npm . . src/`a.ts`/f()."),
            Some(("scip-typescript npm .", "src/`a.ts`/f()."))
        );
        // Two spaces are one inside a name.
        assert_eq!(
            parts("scip-x pkg my  app 1.0 f()."),
            Some(("scip-x pkg my  app", "f()."))
        );
        assert_eq!(parts("local 12"), None);
        assert_eq!(parts("provisional:abc"), None);
        assert_eq!(parts("login"), None);
        assert_eq!(parts(""), None);
    }
}
