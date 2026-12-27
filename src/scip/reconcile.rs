//! Making the stored graph equal to what an index says.
//!
//! The ingest works out every edge an index stands for. This module compares
//! them with the stored ones from the same project: it adds those that are
//! missing, and removes those the index no longer states, along with rows
//! that are left without a purpose. Whatever is not from an index, such as a
//! memory's link to a function, is kept.
//!
//! Nothing records that a cleanup is due or done. Each ingest compares all
//! there is, so it also finishes what an interrupted one left, and clears what
//! versions before this one never removed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::SCIP_ALIAS_TABLE;
use crate::{Axil, AxilError, Direction, EdgeInfo, GraphIndex, Record, RecordId, Result};
use serde::Serialize;
use serde_json::{json, Value};

use crate::scip::names::{is_name_link, link_names};
use crate::scip::nodes::{is_of_one, is_stub, leave_only, scip_symbol, symbol_parts};
use crate::scip::nodes::{Leftovers, Nodes};
use crate::scip::source::{dir_under_base, language_of_symbol, project_base};
use crate::scip::{Confidence, EDGE_DEFINED_IN, EDGE_IMPORTS, EDGE_TYPES};
use crate::scip::{TABLE_ENTITIES, TABLE_IDX_FILES};

/// Edge property that names the project an edge came from; see
/// [`crate::scip::source`].
const SOURCE: &str = "scip_source";

/// Where a stored edge came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin<'e> {
    /// Not from an index.
    Elsewhere,
    /// From an index, by a version that did not record of which project.
    SomeIndex,
    /// From an index of this project.
    Index(&'e str),
}

impl<'e> Origin<'e> {
    fn of(edge: &'e EdgeInfo) -> Self {
        match edge.properties.get(SOURCE).and_then(Value::as_str) {
            Some(source) => Origin::Index(source),
            None if edge.properties.get("scip_grounded") == Some(&Value::Bool(true)) => {
                Origin::SomeIndex
            }
            None => Origin::Elsewhere,
        }
    }
}

type NewEdge = (RecordId, String, RecordId, Value);
type EdgeKey = (RecordId, &'static str, RecordId);

/// The key of an edge of one of the types an ingest makes.
fn key_of(edge: &EdgeInfo) -> Option<EdgeKey> {
    let edge_type = EDGE_TYPES.into_iter().find(|t| *t == edge.edge_type)?;
    Some((edge.from.clone(), edge_type, edge.to.clone()))
}

/// The edges an index stands for, each once.
#[derive(Default)]
pub(crate) struct WantedEdges(HashMap<EdgeKey, Confidence>);

impl WantedEdges {
    /// The same edge can be both stated and inferred; then it is stated.
    pub fn add(
        &mut self,
        from: RecordId,
        edge_type: &'static str,
        to: RecordId,
        confidence: Confidence,
    ) {
        let known = self.0.entry((from, edge_type, to)).or_insert(confidence);
        if confidence == Confidence::Direct {
            *known = confidence;
        }
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn count(&self, edge_type: &str) -> usize {
        self.0.keys().filter(|(_, t, _)| *t == edge_type).count()
    }
}

/// What it takes to bring the stored graph in line with an index.
#[derive(Default)]
pub(crate) struct Changes {
    /// Edges the index states that are not stored.
    missing: Vec<NewEdge>,
    /// Edges from an index that no longer holds.
    outdated: Vec<RecordId>,
    /// Edges from elsewhere on a row that another row replaces, and the same
    /// edges on that other row.
    misplaced: Vec<RecordId>,
    placed: Vec<NewEdge>,
    rows: Leftovers,
    /// How many edges stay that don't tell their project.
    unrecorded: usize,
}

impl Changes {
    pub fn edges_added(&self) -> usize {
        self.missing.len()
    }

    pub fn edges_removed(&self) -> usize {
        self.outdated.len()
    }

    pub fn entities_removed(&self) -> usize {
        self.rows.entities.len()
    }

    pub fn unrecorded_edges(&self) -> usize {
        self.unrecorded
    }

    /// Fail if the graph doesn't take that many more edges, before anything is
    /// written. What is removed makes no room yet: it goes last.
    ///
    /// Another thread can still take the room in between. That interrupts the
    /// ingest like a kill does, and the next one finishes it or says so here.
    pub fn check_room(&self, db: &Axil) -> Result<()> {
        let Some(graph) = db.graph_index_ref() else {
            return Ok(());
        };
        let (count, more) = (graph.edge_count(), self.missing.len() + self.placed.len());
        match graph.edge_limit() {
            Some(limit) if more > 0 && count + more > limit => {
                let message = format!(
                    "the graph has {count} edges and takes {limit}, so the {more} this index \
                     adds don't fit. None was added. Leave generated and vendored code out \
                     of the index, or give parts of the repository a database of their own"
                );
                Err(AxilError::InvalidQuery(message))
            }
            _ => Ok(()),
        }
    }

    /// Move an edge from elsewhere to the rows that stand for its ends now.
    /// Returns those.
    fn place(&mut self, edge: EdgeInfo, nodes: &Nodes) -> [RecordId; 2] {
        let stands_in = |id: &RecordId| nodes.replaced.get(id).unwrap_or(id).clone();
        let (from, to) = (stands_in(&edge.from), stands_in(&edge.to));
        if from != edge.from || to != edge.to {
            self.misplaced.push(edge.id);
            let moved = (from.clone(), edge.edge_type, to.clone(), edge.properties);
            self.placed.push(moved);
        }
        [from, to]
    }

    /// The row an edge moves to may have the same edge already. With other
    /// properties it is another edge: two notes on one link, say.
    fn leave_out_what_is_there(&mut self, graph: &dyn GraphIndex) -> Result<()> {
        let mut placed: Vec<NewEdge> = Vec::with_capacity(self.placed.len());
        let mut seen: HashSet<(RecordId, String, RecordId, String)> = HashSet::new();
        for edge in self.placed.drain(..) {
            let (from, edge_type, to, properties) = &edge;
            let there = graph.edges(from.clone(), Some(edge_type), Direction::Out)?;
            let there = there
                .iter()
                .any(|e| e.to == *to && e.properties == *properties);
            let key = (
                from.clone(),
                edge_type.clone(),
                to.clone(),
                properties.to_string(),
            );
            if !there && seen.insert(key) {
                placed.push(edge);
            }
        }
        self.placed = placed;
        Ok(())
    }

    /// Write it all, in an order that lets the next ingest finish what a kill
    /// interrupts. New comes before old, so that nothing is gone before its
    /// replacement is there. An edge from an index is written before its rows
    /// and removed after them: on a row that is missing it is recognized as a
    /// leftover, whereas a row without edges could be any project's. An edge
    /// from elsewhere is not recognized so. Those only ever exist while both
    /// of their rows do.
    pub fn apply(self, db: &Axil, nodes: &mut Nodes) -> Result<()> {
        if let Some(graph) = db.graph_index_ref() {
            graph.relate_batch(self.missing)?;
        }
        nodes.flush()?;
        if let Some(graph) = db.graph_index_ref() {
            graph.relate_batch(self.placed)?;
            graph.unrelate_batch(&self.misplaced)?;
        }
        nodes.mark_merged()?;
        remove(db, &self.rows, &self.outdated)
    }
}

fn remove(db: &Axil, rows: &Leftovers, edges: &[RecordId]) -> Result<()> {
    let ids = [&rows.entities[..], &rows.aliases, &rows.files].concat();
    db.delete_internal_batch(&ids)?;
    db.audit_deletes(TABLE_ENTITIES, &rows.entities);
    db.audit_deletes(SCIP_ALIAS_TABLE, &rows.aliases);
    db.audit_deletes(TABLE_IDX_FILES, &rows.files);
    if let Some(graph) = db.graph_index_ref() {
        graph.unrelate_batch(edges)?;
    }
    Ok(())
}

/// Compare the stored graph with `wanted`, the edges of an index of `source`.
///
/// With `only_add`, nothing is up for removal. Links of memories to a
/// provisional row still move to the row of its symbol.
pub(crate) fn compare(
    db: &Axil,
    nodes: &mut Nodes,
    wanted: WantedEdges,
    source: &str,
    only_add: bool,
) -> Result<Changes> {
    let mut changes = Changes::default();
    let mut missing = wanted.0;
    if let Some(graph) = db.graph_index_ref() {
        if only_add {
            graph.for_each_edge(&mut |edge| match Origin::of(&edge) {
                Origin::Elsewhere if is_name_link(&edge) => {}
                Origin::Elsewhere => {
                    changes.place(edge, nodes);
                }
                Origin::Index(of) if of != source => {}
                Origin::Index(_) | Origin::SomeIndex => {
                    key_of(&edge).map(|key| missing.remove(&key));
                }
            })?;
        } else {
            compare_all(db, graph, nodes, &mut missing, source, &mut changes)?;
        }
        changes.leave_out_what_is_there(graph)?;
    }
    changes.missing = missing
        .into_iter()
        .map(|((from, edge_type, to), confidence)| {
            let properties = json!({ "confidence": confidence.as_str(), SOURCE: source });
            (from, edge_type.to_string(), to, properties)
        })
        .collect();
    Ok(changes)
}

/// Sort every stored edge into what stays and what goes. Leaves in `missing`
/// the wanted edges that are not stored.
fn compare_all(
    db: &Axil,
    graph: &dyn GraphIndex,
    nodes: &mut Nodes,
    missing: &mut HashMap<EdgeKey, Confidence>,
    source: &str,
    changes: &mut Changes,
) -> Result<()> {
    let mut ends = Ends::default();
    graph.for_each_edge(&mut |edge| {
        let holds = match Origin::of(&edge) {
            // Made anew after this. Until then it keeps no row, and goes
            // with those it is at.
            Origin::Elsewhere if is_name_link(&edge) => return,
            Origin::Elsewhere => {
                ends.linked.extend(changes.place(edge, nodes));
                return;
            }
            Origin::Index(of) if of != source => true,
            // Taken out of `missing` when found, so a second copy of an edge
            // does not hold.
            Origin::Index(_) => key_of(&edge).is_some_and(|key| {
                let stored = edge.properties.get("confidence").and_then(Value::as_str);
                let holds = missing
                    .get(&key)
                    .is_some_and(|c| Some(c.as_str()) == stored);
                if holds {
                    missing.remove(&key);
                }
                holds
            }),
            // Where it starts tells whose it is. One of this project that is
            // still right is written again, with its source.
            Origin::SomeIndex => {
                let is_anothers = nodes.is_of_another_project(&edge);
                changes.unrecorded += usize::from(is_anothers);
                is_anothers
            }
        };
        if holds {
            ends.keep(edge, |id| nodes.is_known(id));
        } else {
            ends.drop(edge, &mut changes.outdated);
        }
    })?;
    changes.unrecorded -= ends.settle(db, &mut changes.outdated)?;
    changes.rows = nodes.leftovers(&ends.linked, &ends.unlinked, &ends.undefined);
    Ok(())
}

/// The rows at the ends of the edges that stay, and of those that go.
#[derive(Default)]
struct Ends {
    linked: HashSet<RecordId>,
    unlinked: HashSet<RecordId>,
    /// Symbols that lose the edge to a file they were defined in.
    undefined: HashSet<RecordId>,
    /// Edges that would stay, were it certain that their rows exist.
    unsettled: Vec<EdgeInfo>,
}

impl Ends {
    fn keep(&mut self, edge: EdgeInfo, is_known: impl Fn(&RecordId) -> bool) {
        if is_known(&edge.from) && is_known(&edge.to) {
            self.linked.extend([edge.from, edge.to]);
        } else {
            self.unsettled.push(edge);
        }
    }

    fn drop(&mut self, edge: EdgeInfo, outdated: &mut Vec<RecordId>) {
        outdated.push(edge.id);
        if edge.edge_type == EDGE_DEFINED_IN {
            self.undefined.insert(edge.from.clone());
        }
        self.unlinked.extend([edge.from, edge.to]);
    }

    /// Look up the rows that were not known. An edge from an index that ends
    /// at a row that is gone goes too: it is what an interrupted cleanup
    /// leaves. Returns how many of those didn't tell their project.
    fn settle(&mut self, db: &Axil, outdated: &mut Vec<RecordId>) -> Result<usize> {
        let mut unrecorded = 0;
        if self.unsettled.is_empty() {
            return Ok(unrecorded);
        }
        // Read once: it can be every edge of a large project.
        let records: HashSet<RecordId> = db.storage().all_record_ids()?.into_iter().collect();
        for edge in std::mem::take(&mut self.unsettled) {
            if records.contains(&edge.from) && records.contains(&edge.to) {
                self.linked.extend([edge.from, edge.to]);
            } else {
                unrecorded += usize::from(matches!(Origin::of(&edge), Origin::SomeIndex));
                self.drop(edge, outdated);
            }
        }
        Ok(unrecorded)
    }
}

/// The nodes that indexes of other projects than `source` account for.
#[derive(Default)]
pub(crate) struct NodesOfOthers {
    /// Symbols that one of them defines, with the files it does in.
    pub defined: HashMap<RecordId, Vec<RecordId>>,
    /// Every node an edge of one of them ends at.
    pub linked: HashSet<RecordId>,
}

/// `is_anothers` tells it of an edge that doesn't record its project. An edge
/// at a row that is not known accounts for nothing: it is what an interrupted
/// cleanup leaves.
pub(crate) fn nodes_of_others(
    db: &Axil,
    source: &str,
    is_anothers: &dyn Fn(&EdgeInfo) -> bool,
    is_known: &dyn Fn(&RecordId) -> bool,
) -> Result<NodesOfOthers> {
    let mut others = NodesOfOthers::default();
    if let Some(graph) = db.graph_index_ref() {
        graph.for_each_edge(&mut |edge| {
            let is_of_another = match Origin::of(&edge) {
                Origin::Elsewhere => false,
                Origin::SomeIndex => is_anothers(&edge),
                Origin::Index(of) => of != source,
            };
            if is_of_another && is_known(&edge.from) && is_known(&edge.to) {
                if edge.edge_type == EDGE_DEFINED_IN {
                    let files = others.defined.entry(edge.from.clone()).or_default();
                    files.push(edge.to.clone());
                }
                others.linked.extend([edge.from, edge.to]);
            }
        })?;
    }
    Ok(others)
}

/// The projects under the repository that the graph knows, but the disk has no
/// file of any more: deleted, or moved, which makes them another project.
/// Named as in [`IngestReport::source`](crate::scip::IngestReport::source).
///
/// The indexer removes the rows of deleted files, and with them what tells
/// which files a project had. Then it counts as gone if its directory is.
///
/// A project outside the repository is never among them. It may well have been
/// indexed on another machine.
pub fn missing_projects(db: &Axil) -> Result<BTreeSet<String>> {
    let mut files: BTreeMap<String, HashSet<RecordId>> = BTreeMap::new();
    if let Some(graph) = db.graph_index_ref() {
        graph.for_each_edge(&mut |edge| {
            if let Origin::Index(source) = Origin::of(&edge) {
                if !files.contains_key(source) {
                    files.insert(source.to_string(), HashSet::new());
                }
                let files = files.get_mut(source).expect("just made");
                match edge.edge_type.as_str() {
                    EDGE_DEFINED_IN => files.extend([edge.to]),
                    // From one file to another.
                    EDGE_IMPORTS => files.extend([edge.from, edge.to]),
                    _ => {}
                }
            }
        })?;
    }
    let base = project_base(db.path());
    let mut missing = BTreeSet::new();
    for (source, files) in files {
        let Some(dir) = dir_under_base(&source) else {
            continue;
        };
        let mut any_left = files.is_empty() && base.join(dir).exists();
        for id in files {
            let row = db.get(&id)?;
            let path = row.as_ref().and_then(|row| row.data.get("path"));
            if path
                .and_then(Value::as_str)
                .is_some_and(|path| base.join(path).exists())
            {
                any_left = true;
                break;
            }
        }
        if !any_left {
            missing.insert(source);
        }
    }
    Ok(missing)
}

/// Where edges came from, as [`remove_sources`] asks about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeSource<'a> {
    /// This project, named as in
    /// [`IngestReport::source`](crate::scip::IngestReport::source).
    Project(&'a str),
    /// It is not known, as versions stored them that did not record it. The
    /// language is, for an edge that starts at a symbol that isn't local to a
    /// document: named as for a project, for example `rust`.
    Unrecorded(Option<&'a str>),
}

/// What [`remove_sources`] removed, or with `dry_run` would have.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct RemovedSources {
    /// Edges removed, by the project they came from; under `unknown` those
    /// from before edges recorded it.
    pub sources: BTreeMap<String, usize>,
    pub edges_removed: usize,
    pub entities_removed: usize,
}

/// Remove everything that came from projects that are `gone`.
///
/// An ingest replaces what earlier ones of the same project left, but no
/// ingest comes for a project that no longer exists. `gone` is asked once for
/// each source the graph has edges of.
///
/// What was stored of a project without recording it is replaced when the
/// project is ingested again. So what remains [`EdgeSource::Unrecorded`] when
/// every project of a language has been is from packages that are no more. If
/// that is gone, so are symbols without any edge that are of a package no index
/// has.
pub fn remove_sources(
    db: &Axil,
    gone: &dyn Fn(EdgeSource) -> bool,
    dry_run: bool,
) -> Result<RemovedSources> {
    let mut report = RemovedSources::default();
    let Some(graph) = db.graph_index_ref() else {
        return Ok(report);
    };
    let entities = db.list(TABLE_ENTITIES)?;
    let files = db.list(TABLE_IDX_FILES)?;
    let known: HashSet<&RecordId> = entities.iter().chain(&files).map(|row| &row.id).collect();
    let languages: HashMap<&RecordId, String> = entities
        .iter()
        .filter_map(|row| Some((&row.id, scip_symbol(row)?)))
        .filter(|(_, symbol)| symbol_parts(symbol).is_some())
        .map(|(id, symbol)| (id, language_of_symbol(symbol)))
        .collect();
    let mut projects: HashMap<String, bool> = HashMap::new();
    let mut unrecorded: HashMap<Option<&str>, bool> = HashMap::new();
    let mut outdated: Vec<RecordId> = Vec::new();
    let mut ends = Ends::default();
    // Symbols that an index which is not gone accounts for.
    let mut in_use: HashSet<RecordId> = HashSet::new();
    // Those that one defines, and the files it does in.
    let mut defined: HashMap<RecordId, Vec<RecordId>> = HashMap::new();
    graph.for_each_edge(&mut |edge| {
        if is_name_link(&edge) {
            return;
        }
        let (is_gone, name) = match Origin::of(&edge) {
            Origin::Elsewhere => (false, ""),
            Origin::SomeIndex => {
                let language = languages.get(&edge.from).map(String::as_str);
                let is_gone = *unrecorded
                    .entry(language)
                    .or_insert_with(|| gone(EdgeSource::Unrecorded(language)));
                (is_gone, "unknown")
            }
            Origin::Index(source) => {
                let is_gone = match projects.get(source) {
                    Some(answer) => *answer,
                    None => *projects
                        .entry(source.to_string())
                        .or_insert(gone(EdgeSource::Project(source))),
                };
                (is_gone, source)
            }
        };
        // Without its rows an edge from an index is what an interruption left.
        let is_whole = known.contains(&edge.from) && known.contains(&edge.to);
        let origin = Origin::of(&edge);
        if is_gone || (!is_whole && origin != Origin::Elsewhere) {
            *report.sources.entry(name.to_string()).or_default() += 1;
            ends.drop(edge, &mut outdated);
        } else {
            if matches!(origin, Origin::Index(_)) {
                in_use.insert(edge.from.clone());
            }
            if edge.edge_type == EDGE_DEFINED_IN {
                let files = defined.entry(edge.from.clone()).or_default();
                files.push(edge.to.clone());
            }
            ends.linked.extend([edge.from, edge.to]);
        }
    })?;
    let package = |row| {
        let parts = scip_symbol(row).and_then(symbol_parts);
        parts.map(|parts| parts.package)
    };
    // A symbol nothing refers to may be one that its index only lists. If it
    // is of a package that no index has any more, it is not.
    let packages: HashSet<&str> = entities
        .iter()
        .filter(|row| in_use.contains(&row.id))
        .filter_map(package)
        .collect();
    let paths: HashMap<&RecordId, &str> = files
        .iter()
        .filter_map(|row| Some((&row.id, row.data.get("path")?.as_str()?)))
        .collect();
    let mut rows = Leftovers::default();
    let mut displaced: Vec<Record> = Vec::new();
    // Where the symbols that stay are still defined, by any of their rows, and
    // which of them lose an edge.
    let mut places: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut affected: HashSet<&str> = HashSet::new();
    let mut left: HashSet<&str> = HashSet::new();
    let mut removed: HashSet<&str> = HashSet::new();
    for row in &entities {
        let mut goes = scip_symbol(row).is_some() && !ends.linked.contains(&row.id);
        if goes && !ends.unlinked.contains(&row.id) {
            let language = languages.get(&row.id).map(String::as_str);
            goes = package(row).is_some_and(|package| !packages.contains(package))
                && *unrecorded
                    .entry(language)
                    .or_insert_with(|| gone(EdgeSource::Unrecorded(language)));
        }
        if goes {
            rows.entities.push(row.id.clone());
            affected.extend(scip_symbol(row));
        } else if let Some(symbol) = scip_symbol(row) {
            let defined_in = defined.get(&row.id).into_iter().flatten();
            let known: HashSet<&str> = defined_in.filter_map(|f| paths.get(f).copied()).collect();
            if ends.unlinked.contains(&row.id) {
                // Kept for a memory, say, though the code it was in is gone.
                let mut row = row.clone();
                if leave_only(&mut row, &known) {
                    row.updated_at = chrono::Utc::now();
                    displaced.push(row);
                }
                affected.insert(symbol);
            }
            places.entry(symbol).or_default().extend(known);
        }
        let symbols = if goes { &mut removed } else { &mut left };
        symbols.extend(row.data.get("canonical_id").and_then(Value::as_str));
    }
    if !affected.is_empty() {
        for alias in db.list(SCIP_ALIAS_TABLE)? {
            let of = alias.data.get("canonical_id").and_then(Value::as_str);
            // Another row may stand for the same symbol, and needs them.
            let goes = of.is_some_and(|symbol| match left.contains(symbol) {
                true => {
                    affected.contains(symbol)
                        && places
                            .get(symbol)
                            .is_some_and(|places| !is_of_one(&alias, places))
                }
                false => removed.contains(symbol),
            });
            if goes {
                rows.aliases.push(alias.id);
            }
        }
    }
    for row in &files {
        if is_stub(row) && ends.unlinked.contains(&row.id) && !ends.linked.contains(&row.id) {
            rows.files.push(row.id.clone());
        }
    }
    report.edges_removed = outdated.len();
    report.entities_removed = rows.entities.len();
    if !dry_run {
        db.storage().insert_batch(&displaced)?;
        remove(db, &rows, &outdated)?;
        if report.edges_removed + report.entities_removed > 0 {
            // A name that two symbols had may be left with one.
            link_names(db)?;
        }
    }
    Ok(report)
}
