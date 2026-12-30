//! SCIP (Sourcegraph Code Intelligence Protocol) ingest for Axil.
//!
//! Parses a `*.scip` protobuf file, translates it into Axil records and
//! edges, and upgrades any pre-existing provisional entities (from the
//! regex extractor in [`crate::entity`]) to their grounded SCIP
//! canonical ids.
//!
//! **Intentionally narrow:** we consume SCIP, we do not produce it.
//! Users run an indexer (`scip-rust`, `scip-python`, `scip-typescript`, …)
//! to generate `index.scip`; we ingest it here.
//!
//! Edges emitted:
//!   - `entity-[:defined_in]->file` (direct)
//!   - `entity-[:references]->entity` (direct, from `SymbolInformation.relationships.is_reference`;
//!     heuristic, a definition that names one of the project's types, fields or constants)
//!   - `entity-[:implements]->entity` (direct, from `is_implementation`)
//!   - `entity-[:type_of]->entity` (direct, from `is_type_definition`)
//!   - `entity-[:calls]->entity` (heuristic: a definition that names a function, method or macro)
//!   - `file-[:imports]->file` (heuristic: `SymbolRole::Import`)
//!
//! Document-local symbols (`local 3`: variables, closures, …) get no entity
//! and no edges. Neither do references to types and values from outside the
//! project; see [`IngestReport::skipped_references`].
//!
//! An index is the whole truth about its project. Each edge records which
//! project it came from, and an ingest replaces what earlier ones of the same
//! project left: edges that no longer hold are removed, as are symbols that
//! nothing refers to any more. Everything else in the graph stays, including
//! what links memories to code. See [`IngestOptions::partial`] for an index
//! that covers only part of its project, and [`remove_sources`] for projects
//! that no longer exist.

mod edited;
mod names;
mod nodes;
pub mod proto;
mod reconcile;
mod source;
mod walk;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::{Axil, AxilError, Record, RecordId, Result};
use serde::Serialize;

pub use edited::edited_symbols;
pub use names::{link_names, Match, NameLinks, SymbolNames, EDGE_NAMES};
use nodes::{Nodes, Symbols, Upgrade};
pub use proto::{decode_index, symbol_role};
use reconcile::WantedEdges;
pub use reconcile::{missing_projects, remove_sources, EdgeSource, RemovedSources};
pub use source::project_base;
pub use walk::{neighborhood, Reached};

pub const EDGE_DEFINED_IN: &str = "defined_in";
pub const EDGE_REFERENCES: &str = "references";
pub const EDGE_IMPLEMENTS: &str = "implements";
pub const EDGE_TYPE_OF: &str = "type_of";
pub const EDGE_CALLS: &str = "calls";
pub const EDGE_IMPORTS: &str = "imports";

/// Every type of edge an ingest makes.
const EDGE_TYPES: [&str; 6] = [
    EDGE_DEFINED_IN,
    EDGE_REFERENCES,
    EDGE_IMPLEMENTS,
    EDGE_TYPE_OF,
    EDGE_CALLS,
    EDGE_IMPORTS,
];

pub const TABLE_ENTITIES: &str = "_entities";
pub const TABLE_IDX_FILES: &str = "_idx_files";

/// Whether a SCIP symbol can be a node of the graph.
///
/// One that is local to its document (`local 3`) can't. SCIP numbers these
/// per document, so the same string names unrelated variables in different
/// files. As a node it would join every file that has one, and no other
/// document can refer to it anyway.
///
/// Nor can the empty symbol: an occurrence without one only highlights
/// syntax.
fn is_node(symbol: &str) -> bool {
    !symbol.is_empty() && !symbol.starts_with("local ")
}

/// The edge that a definition gets to a symbol it names, or `None` if that
/// reference stays out of the graph.
///
/// SCIP records that a symbol is named, not what is done with it, so the kind
/// of symbol decides, read from its last descriptor: `f().` or `f(+1).` is a
/// function or method and `m!` a macro. Naming one of those is taken as a call
/// wherever it is defined, so "what uses this library function?" still works.
/// Types and values (`T#`, `field.`) are worth an edge only inside the project
/// (`in_project`): every file names `String` or `Option`, so as nodes they
/// would connect everything to everything. A module (`module/`) does the same
/// within the project, since naming it is only the path to something else that
/// is named as well: `crate::auth::login` names the whole crate. Parameters
/// (`(p)`) and type parameters (`[T]`) mean nothing outside the definition
/// they belong to.
///
/// A name that needs other characters is quoted with backticks, inside the
/// descriptor's own punctuation, so the last characters are always that
/// punctuation.
fn reference_edge(symbol: &str, in_project: bool) -> Option<&'static str> {
    if !is_node(symbol) {
        return None;
    }
    if symbol.ends_with(").") || symbol.ends_with('!') {
        return Some(EDGE_CALLS);
    }
    let left_out = symbol.ends_with(['/', ')', ']']);
    (in_project && !left_out).then_some(EDGE_REFERENCES)
}

/// Summary of an ingest run. `applied = false` indicates a dry-run.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct IngestReport {
    pub applied: bool,
    /// The project the index describes, as `<language>:<directory>` with the
    /// directory relative to the repository, for example `rust:.` or
    /// `python:clients/python`. Every edge records it.
    pub source: String,
    pub indexer_name: String,
    pub indexer_version: String,
    pub symbol_count: usize,
    pub document_count: usize,
    pub defined_in_edges: usize,
    pub references_edges: usize,
    pub implements_edges: usize,
    pub type_of_edges: usize,
    pub calls_edges: usize,
    pub imports_edges: usize,
    /// References inside a definition that get no edge all the same: to local
    /// variables, parameters and modules, and to types, fields and constants
    /// from outside the project.
    pub skipped_references: usize,
    /// Edges the index stands for that were not stored yet.
    pub edges_added: usize,
    /// Edges of an earlier ingest that no longer hold.
    pub edges_removed: usize,
    /// Entities created for symbols not yet seen.
    pub entities_created: usize,
    /// Entities of the version of the project before this one that now stand
    /// for the same symbol of this version.
    pub entities_carried_over: usize,
    /// Entities of an earlier ingest that nothing refers to any more.
    pub entities_removed: usize,
    /// Provisional entities rewritten to grounded canonical ids.
    pub provisional_upgraded: usize,
    /// Provisional entities left alone because SCIP didn't provide
    /// enough scope to disambiguate them.
    pub provisional_ambiguous: usize,
    /// Names in memories that are linked to a symbol of the graph now, of any
    /// project; see [`link_names`]. 0 for a dry run.
    pub names_linked: usize,
    /// Edges that versions before this one stored without their project, and
    /// that aren't of this one. They stay until
    /// [`remove_sources`] is told that all projects have been ingested.
    pub unrecorded_edges: usize,
}

impl IngestReport {
    pub fn total_edges(&self) -> usize {
        self.defined_in_edges
            + self.references_edges
            + self.implements_edges
            + self.type_of_edges
            + self.calls_edges
            + self.imports_edges
    }
}

/// How a ranked relationship was derived. Persisted on edge properties
/// so downstream recall can down-weight heuristic edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// Directly stated in SCIP data (no inference).
    Direct,
    /// Derived via enclosing-range or import-role heuristics.
    Heuristic,
}

impl Confidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            Confidence::Direct => "direct",
            Confidence::Heuristic => "heuristic",
        }
    }
}

/// Ingest a SCIP index file into the given Axil database.
///
/// Afterwards the graph holds what the index says about its project, and
/// nothing an earlier index of that project said that is no longer so. Ingesting
/// the same file again changes nothing.
pub fn ingest_scip(db: &Axil, scip_path: &Path) -> Result<IngestReport> {
    ingest_scip_opts(db, scip_path, IngestOptions::default())
}

#[derive(Debug, Clone, Default)]
pub struct IngestOptions {
    /// When true, don't write anything. Count would-be operations and
    /// return the report. The passes run exactly as they do for real, down
    /// to the ids they hand out, so that the counts match; only the writes
    /// are left out. The counts are for this index alone: a dry run of
    /// another one does not know what this one would have stored.
    pub dry_run: bool,
    /// When true, remove and rename nothing: only add to what is stored, and
    /// note where the symbols it defines are now. For an index that covers
    /// part of its project, such as one build target: taken as the whole
    /// project, it would remove what the indexes of the other parts brought in.
    pub partial: bool,
}

pub fn ingest_scip_opts(db: &Axil, scip_path: &Path, opts: IngestOptions) -> Result<IngestReport> {
    ingest_scip_as(db, scip_path, scip_path, opts)
}

/// Like [`ingest_scip_opts`], for an index that is to be moved to `name`
/// afterwards. One that doesn't say where its project is goes by its path, and
/// replaces what the last index at that path brought in.
pub fn ingest_scip_as(
    db: &Axil,
    scip_path: &Path,
    name: &Path,
    opts: IngestOptions,
) -> Result<IngestReport> {
    // Library-side guard: SCIP ingest fundamentally writes call/ref/
    // implements/type_of edges. Without a graph plugin attached,
    // `relate_once` silently early-returns and the resulting
    // IngestReport claims thousands of edges while zero are persisted.
    // The CLI auto-attaches via `open_for_scip_ingest`; this catches
    // the same misuse from library callers. `dry_run` is exempt
    // because it doesn't write anything anyway.
    if !opts.dry_run && db.graph_index_ref().is_none() {
        return Err(AxilError::plugin(
            "SCIP ingest requires a graph plugin — open the DB with \
             `with_graph_engine()` (or use `axil ingest-scip`, which \
             attaches it automatically). Without a graph store, edge \
             counts in IngestReport would be misleading: the rows \
             land but the edges silently drop."
                .to_string(),
        ));
    }

    let bytes = std::fs::read(scip_path)
        .map_err(|e| AxilError::plugin(format!("reading {}: {e}", scip_path.display())))?;
    let mut index =
        decode_index(&bytes).map_err(|e| AxilError::plugin(format!("SCIP decode failed: {e}")))?;
    let source = source::of_index(&index, name, &project_base(db.path()));
    let mut documents: HashSet<String> = HashSet::new();
    documents.extend(index.documents.iter().map(source::document_path));
    source::use_repository_paths(&mut index, &source);
    documents.extend(index.documents.iter().map(source::document_path));
    let index = index;

    let mut report = IngestReport {
        applied: !opts.dry_run,
        source: source.clone(),
        ..Default::default()
    };

    if let Some(meta) = &index.metadata {
        if let Some(tool) = &meta.tool_info {
            report.indexer_name = tool.name.clone();
            report.indexer_version = tool.version.clone();
        }
    }
    report.document_count = index.documents.len();
    // An index without documents (an empty file decodes as one) is no
    // evidence that the project is gone.
    let only_add = opts.partial || index.documents.is_empty();

    // Pass 1: index all SymbolInformation rows across documents + externals
    // so we know which symbols have Definition occurrences and where they
    // live. This map keys `symbol_string → (document_path, display_name,
    // kind, language)`.
    let mut symbol_info: HashMap<String, SymbolMeta> = HashMap::new();
    // The symbols this index defines: the project's own.
    let mut in_project: HashSet<&str> = HashSet::new();
    let mut definitions: HashMap<&str, DefLocation> = HashMap::new();
    // Every symbol that appears in the index at all.
    let mut named: HashSet<&str> = HashSet::new();
    for doc in &index.documents {
        // Not the ones local to a document: every document has a `local 1`,
        // and it is another one in the next index.
        let symbols = doc.symbols.iter().map(|s| s.symbol.as_str());
        in_project.extend(symbols.filter(|symbol| is_node(symbol)));
        for occ in &doc.occurrences {
            named.insert(&occ.symbol);
            if (occ.symbol_roles & symbol_role::DEFINITION) != 0 && is_node(&occ.symbol) {
                in_project.insert(&occ.symbol);
                if let Some(location) = scip_def_location(&doc.relative_path, occ) {
                    definitions.entry(&occ.symbol).or_insert(location);
                }
            }
        }
        for sym in &doc.symbols {
            named.insert(&sym.symbol);
            named.extend(sym.relationships.iter().map(|rel| rel.symbol.as_str()));
        }
        let axil_lang = normalize_scip_language(&doc.language);
        for sym in &doc.symbols {
            if !is_node(&sym.symbol) {
                continue;
            }
            symbol_info.insert(
                sym.symbol.clone(),
                SymbolMeta {
                    document: Some(doc.relative_path.clone()),
                    display_name: sym.display_name.clone(),
                    kind: sym.kind,
                    language: axil_lang.clone(),
                },
            );
        }
    }
    for sym in &index.external_symbols {
        named.insert(&sym.symbol);
        if !is_node(&sym.symbol) {
            continue;
        }
        symbol_info.entry(sym.symbol.clone()).or_insert(SymbolMeta {
            document: None,
            display_name: sym.display_name.clone(),
            kind: sym.kind,
            language: None,
        });
    }

    report.symbol_count = symbol_info.len();

    // Pass 0 — find the provisional entities the index has the symbol of,
    // BEFORE we start creating new rows for SCIP symbols. That way the symbol
    // gets their row and no duplicate is made.
    //
    // All of it goes by one reading of the table: another thread can write to
    // it in between.
    let entities = db.list(TABLE_ENTITIES)?;
    let provisional_candidates = provisional_entities(&entities);
    let upgrades = if provisional_candidates.is_empty() {
        Vec::new()
    } else {
        plan_upgrades(
            &entities,
            &provisional_candidates,
            &symbol_info,
            &in_project,
            &mut report,
        )
    };

    let symbols = Symbols {
        meta: &symbol_info,
        definitions: &definitions,
        in_project: &in_project,
        named: &named,
        documents: &documents,
    };
    // Rows are created lazily during the passes and written, like the edges,
    // at the end: per-record commits would dominate the time an ingest of a
    // large index takes.
    let mut nodes = Nodes::load(db, symbols, &source, !only_add, entities, upgrades)?;
    let mut edges = WantedEdges::default();

    // Progress line: SCIP ingest on a 14-crate workspace processes
    // hundreds of documents; without periodic output users see nothing
    // for minutes and assume the process is hung. Emit every 100 docs.
    let total_docs = index.documents.len();
    let progress_interval = (total_docs / 20).max(50);
    let progress_enabled = total_docs >= 100 && !opts.dry_run;
    if progress_enabled {
        crate::diagln!(
            "axil ingest-scip: {total_docs} documents, {} symbols",
            report.symbol_count
        );
    }
    // Pass 2: emit `defined_in` edges (direct) for every document's
    // Definition occurrences, and materialize file records if missing.
    for (doc_idx, doc) in index.documents.iter().enumerate() {
        if progress_enabled && doc_idx > 0 && doc_idx % progress_interval == 0 {
            crate::diagln!(
                "axil ingest-scip: {}/{} docs, {} new entities, {} edges",
                doc_idx,
                total_docs,
                nodes.created(),
                edges.len(),
            );
        }
        // Walk occurrences once, grouping by enclosing definition.
        // Definitions on this document give us both an `entity` row and
        // a `defined_in` edge to the file. Local ones are left out here too,
        // so a call inside a closure is credited to the function around it.
        let mut defs_in_doc: Vec<(&proto::Occurrence, RecordId)> = Vec::new();
        for occ in &doc.occurrences {
            let is_def = (occ.symbol_roles & symbol_role::DEFINITION) != 0;
            if !is_def || !is_node(&occ.symbol) {
                continue;
            }
            let entity_rid = nodes.entity(&occ.symbol);
            edges.add(
                entity_rid.clone(),
                EDGE_DEFINED_IN,
                nodes.file(&doc.relative_path),
                Confidence::Direct,
            );
            defs_in_doc.push((occ, entity_rid));
        }

        let enclosing = EnclosingDefinitions::new(&defs_in_doc);

        // Pass 3 (same document): `calls` and `references` edges via
        // enclosing-range heuristic. For each non-Definition occurrence X,
        // find the definition D whose range encloses X's range; emit
        // `D calls X` or `D references X`, by what kind of symbol X is.
        for occ in &doc.occurrences {
            let roles = occ.symbol_roles;
            let is_def = (roles & symbol_role::DEFINITION) != 0;
            if is_def || occ.symbol.is_empty() {
                continue;
            }
            // Skip import roles here — they drive file imports separately.
            if (roles & symbol_role::IMPORT) != 0 {
                continue;
            }
            let Some(caller_rid) = enclosing.around(occ) else {
                continue;
            };
            let known = in_project.contains(occ.symbol.as_str());
            let Some(edge_type) = reference_edge(&occ.symbol, known) else {
                report.skipped_references += 1;
                continue;
            };
            let callee_rid = nodes.entity(&occ.symbol);
            if *caller_rid == callee_rid {
                continue; // a definition can't "call" itself in this sense.
            }
            edges.add(
                caller_rid.clone(),
                edge_type,
                callee_rid,
                Confidence::Heuristic,
            );
        }

        // Pass 4: file-level `imports` edges (heuristic).
        // For each occurrence with SymbolRole::Import, find the document
        // the imported symbol is defined in and emit `this_file -> that_file`.
        let mut seen_imports: std::collections::HashSet<String> = std::collections::HashSet::new();
        for occ in &doc.occurrences {
            if (occ.symbol_roles & symbol_role::IMPORT) == 0 {
                continue;
            }
            let Some(other_doc) = symbol_info
                .get(&occ.symbol)
                .and_then(|m| m.document.as_deref())
            else {
                continue;
            };
            if other_doc == doc.relative_path {
                continue;
            }
            if !seen_imports.insert(other_doc.to_string()) {
                continue;
            }
            edges.add(
                nodes.file(&doc.relative_path),
                EDGE_IMPORTS,
                nodes.file(other_doc),
                Confidence::Heuristic,
            );
        }
    }

    // Pass 5: direct relationships from SymbolInformation (references,
    // implements, type_of). These live on SymbolInformation.relationships
    // and apply to the symbol they're attached to.
    for doc in &index.documents {
        for sym in &doc.symbols {
            if !is_node(&sym.symbol) {
                continue;
            }
            let from_rid = nodes.entity(&sym.symbol);
            for rel in &sym.relationships {
                if !is_node(&rel.symbol) {
                    continue;
                }
                for (stated, edge_type) in [
                    (rel.is_reference, EDGE_REFERENCES),
                    (rel.is_implementation, EDGE_IMPLEMENTS),
                    (rel.is_type_definition, EDGE_TYPE_OF),
                ] {
                    if stated {
                        edges.add(
                            from_rid.clone(),
                            edge_type,
                            nodes.entity(&rel.symbol),
                            Confidence::Direct,
                        );
                    }
                }
            }
        }
    }

    report.defined_in_edges = edges.count(EDGE_DEFINED_IN);
    report.references_edges = edges.count(EDGE_REFERENCES);
    report.implements_edges = edges.count(EDGE_IMPLEMENTS);
    report.type_of_edges = edges.count(EDGE_TYPE_OF);
    report.calls_edges = edges.count(EDGE_CALLS);
    report.imports_edges = edges.count(EDGE_IMPORTS);
    report.entities_created = nodes.created();
    report.entities_carried_over = nodes.renamed();

    let changes = reconcile::compare(db, &mut nodes, edges, &source, only_add)?;
    report.edges_added = changes.edges_added();
    report.edges_removed = changes.edges_removed();
    report.entities_removed = changes.entities_removed();
    report.unrecorded_edges = changes.unrecorded_edges();
    changes.check_room(db)?;
    if !opts.dry_run {
        if progress_enabled {
            crate::diagln!(
                "axil ingest-scip: writing {} new entities, {} new edges; removing {} edges, {} entities",
                report.entities_created,
                report.edges_added,
                report.edges_removed,
                report.entities_removed,
            );
        }
        changes.apply(db, &mut nodes)?;
        report.names_linked = link_names(db)?.linked;
    }

    Ok(report)
}

#[derive(Debug, Clone, Default)]
struct SymbolMeta {
    /// `relative_path` of the Document that contains the definition,
    /// if any. `None` for external symbols.
    document: Option<String>,
    display_name: String,
    #[allow(dead_code)]
    kind: i32,
    language: Option<String>,
}

#[derive(Debug, Clone)]
struct ProvisionalEntity {
    record_id: RecordId,
    display_name: String,
    lang_hint: Option<String>,
    old_canonical_id: String,
}

fn provisional_entities(rows: &[Record]) -> Vec<ProvisionalEntity> {
    let mut out = Vec::new();
    for r in rows {
        let Some(cid) = r.data.get("canonical_id").and_then(|v| v.as_str()) else {
            continue;
        };
        // A row that was merged into another one stays, marked as such.
        if !cid.starts_with("provisional:") || r.data.get("_merged_into").is_some() {
            continue;
        }
        let display = r
            .data
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let lang = r
            .data
            .get("entity_type")
            .and_then(|v| v.get("code_symbol"))
            .and_then(|v| v.get("lang_hint"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        out.push(ProvisionalEntity {
            record_id: r.id.clone(),
            display_name: display,
            lang_hint: lang,
            old_canonical_id: cid.to_string(),
        });
    }
    out
}

/// Definition location captured from a SCIP Definition occurrence —
/// (path, line_start, line_end), all 1-indexed lines. Stored on the
/// `_entities` row at insert time so the indexer's proxy builder can
/// fill `line_end` precisely without re-parsing SCIP later.
type DefLocation = (String, usize, usize);

/// Map SCIP's `Document.language` string (e.g. `"Rust"`, `"TypeScript"`,
/// `"Python"`) onto the short language tag the regex extractor emits
/// (`"rust"`, `"ts"`, `"python"`). Unknown languages fall back to a
/// lowercased version of the original string.
fn normalize_scip_language(scip_lang: &str) -> Option<String> {
    if scip_lang.is_empty() {
        return None;
    }
    let tag = match scip_lang.to_ascii_lowercase().as_str() {
        "rust" => "rust",
        "python" => "python",
        "typescript" | "ts" => "ts",
        "javascript" | "js" => "ts", // JS and TS share the extractor key
        "go" => "go",
        "java" | "kotlin" => "java",
        "ruby" => "ruby",
        "scala" => "scala",
        "c" | "c++" | "cpp" => "cpp",
        other => return Some(other.to_string()),
    };
    Some(tag.to_string())
}

/// Derive a readable display name from a SCIP symbol string when the
/// indexer did not supply `SymbolInformation.display_name`. SCIP symbols
/// look like `rust-analyzer cargo axil-core 0.4.0 db/Axil#open().`; we
/// take the last whitespace-separated token, then trim trailing
/// punctuation and the leading scope path.
fn display_name_from_symbol(symbol: &str) -> String {
    let tail = symbol.rsplit(' ').next().unwrap_or(symbol);
    let trimmed = tail.trim_end_matches(['.', '#', '(', ')']);
    let leaf = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if leaf.is_empty() {
        symbol.to_string()
    } else {
        leaf.to_string()
    }
}

/// Finds the definition around a position in a document: the tightest one, if
/// several enclose it, and the first in the index of those that tie.
struct EnclosingDefinitions {
    /// The positions where the answer changes, in order, each with the answer
    /// from there on.
    changes: Vec<((i32, i32), Option<RecordId>)>,
}

impl EnclosingDefinitions {
    fn new(defs_in_doc: &[(&proto::Occurrence, RecordId)]) -> Self {
        // Prefer `enclosing_range` when the indexer supplies it; it
        // spans the full body of the definition. Otherwise fall back to
        // `range` (just the name), which will miss nested calls — that's
        // an acknowledged heuristic gap.
        let mut spans: Vec<_> = defs_in_doc
            .iter()
            .enumerate()
            .filter_map(|(place, (def, id))| {
                let range = match def.enclosing_range.is_empty() {
                    true => &def.range,
                    false => &def.enclosing_range,
                };
                let (start, end, width) = range_span(range)?;
                Some((start, end, (width, place), id))
            })
            .collect();
        let mut positions: Vec<(i32, i32)> = spans.iter().flat_map(|s| [s.0, s.1]).collect();
        positions.sort_unstable();
        positions.dedup();
        spans.sort_by_key(|span| span.0);

        let mut coming = spans.into_iter().peekable();
        // Those that have started, the tightest on top. One that has ended
        // is only in the way there.
        let mut open = BinaryHeap::new();
        let mut changes = Vec::with_capacity(positions.len());
        for position in positions {
            while let Some((_, end, width, id)) = coming.next_if(|span| span.0 <= position) {
                open.push(Reverse((width, end, id)));
            }
            while open.peek().is_some_and(|top| top.0 .1 <= position) {
                open.pop();
            }
            changes.push((position, open.peek().map(|top| top.0 .2.clone())));
        }
        Self { changes }
    }

    fn around(&self, occurrence: &proto::Occurrence) -> Option<&RecordId> {
        let position = first_point(&occurrence.range)?;
        let after = self.changes.partition_point(|(from, _)| *from <= position);
        self.changes[..after].last()?.1.as_ref()
    }
}

fn first_point(range: &[i32]) -> Option<(i32, i32)> {
    match range.len() {
        3 | 4 => Some((range[0], range[1])),
        _ => None,
    }
}

/// Extract a `(path, line_start, line_end)` tuple from a SCIP Definition
/// occurrence. Prefers `enclosing_range` (covers the whole symbol body)
/// over `range` (just the name token). SCIP encodes lines 0-indexed; we
/// convert to 1-indexed to match how the indexer numbers lines.
fn scip_def_location(path: &str, occ: &proto::Occurrence) -> Option<DefLocation> {
    let r = if !occ.enclosing_range.is_empty() {
        occ.enclosing_range.as_slice()
    } else {
        occ.range.as_slice()
    };
    let (start, end, _) = range_span(r)?;
    let ls = (start.0 as i64).max(0) as usize + 1;
    let le = (end.0 as i64).max(start.0 as i64) as usize + 1;
    Some((path.to_string(), ls, le))
}

fn range_span(range: &[i32]) -> Option<((i32, i32), (i32, i32), i64)> {
    let (start, end) = match range.len() {
        3 => ((range[0], range[1]), (range[0], range[2])),
        4 => ((range[0], range[1]), (range[2], range[3])),
        _ => return None,
    };
    // A rough "width" used only for tightness-ranking; lines * 10000 + col.
    let width = ((end.0 - start.0) as i64).max(0) * 10_000 + ((end.1 - start.1) as i64).max(0);
    Some((start, end, width))
}

/// Which provisional entities get their SCIP-grounded canonical id: those
/// whose `display_name + lang_hint` match exactly one function, type or macro
/// the project defines. Never silently merges on ambiguous matches: this is
/// for good, unlike what [`link_names`] does. Writes nothing.
///
/// A field or a symbol of a library is no match. The words before a name are
/// all that marks it as a declaration, and "no trait change" has them too.
fn plan_upgrades(
    entities: &[Record],
    candidates: &[ProvisionalEntity],
    symbol_info: &HashMap<String, SymbolMeta>,
    in_project: &HashSet<&str>,
    report: &mut IngestReport,
) -> Vec<Upgrade> {
    let mut upgrades = Vec::new();
    // Pre-group SCIP symbols by (display_name, language) for fast lookup.
    let mut by_name_lang: HashMap<(String, Option<String>), Vec<&String>> = HashMap::new();
    for (sym_str, meta) in symbol_info {
        if !in_project.contains(sym_str.as_str()) || !names::can_be_declared_as(sym_str) {
            continue;
        }
        let disp = if meta.display_name.is_empty() {
            display_name_from_symbol(sym_str)
        } else {
            meta.display_name.clone()
        };
        by_name_lang
            .entry((disp, meta.language.clone()))
            .or_default()
            .push(sym_str);
    }

    // Build a single set of all canonical ids currently in `_entities` so
    // the per-candidate `has_grounded` check is O(1) instead of an
    // O(N²) repeated table scan.
    let mut grounded_ids: std::collections::HashSet<String> = entities
        .iter()
        .filter_map(|r| {
            r.data
                .get("canonical_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .collect();

    for prov in candidates {
        let key = (prov.display_name.clone(), prov.lang_hint.clone());
        let Some(matches) = by_name_lang.get(&key) else {
            continue;
        };
        if matches.len() != 1 {
            report.provisional_ambiguous += 1;
            continue;
        }
        let grounded = matches[0].as_str();
        report.provisional_upgraded += 1;
        upgrades.push(Upgrade {
            id: prov.record_id.clone(),
            provisional: prov.old_canonical_id.clone(),
            symbol: grounded.to_string(),
            // Also when an earlier candidate becomes that symbol.
            is_taken: !grounded_ids.insert(grounded.to_string()),
        });
    }
    upgrades
}

// ── Discovery: `axil doctor` helper ──────────────────────────────────

/// A SCIP index file discovered on disk.
#[derive(Debug, Clone)]
pub struct ScipFile {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_secs_ago: u64,
}

/// Scan the given roots for `*.scip` files. Does not recurse into
/// subdirectories beyond the first level — this is a detection helper,
/// not a walker. Accepts the repo root and `.axil/`.
pub fn discover_scip_files(roots: &[&Path]) -> Vec<ScipFile> {
    let mut found = Vec::new();
    let now = SystemTime::now();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(ext) = path.extension() else {
                continue;
            };
            if ext != "scip" {
                continue;
            }
            let (size_bytes, modified_secs_ago) = std::fs::metadata(&path)
                .and_then(|m| {
                    let size = m.len();
                    let mtime = m.modified().unwrap_or(now);
                    let age = now.duration_since(mtime).unwrap_or_default().as_secs();
                    Ok((size, age))
                })
                .unwrap_or((0, 0));
            found.push(ScipFile {
                path,
                size_bytes,
                modified_secs_ago,
            });
        }
    }
    found
}

/// Inspect a SCIP file without ingesting it: return tool name/version
/// and basic counts. Used by `axil doctor` to print diagnostics.
pub fn inspect_scip(path: &Path) -> Result<IngestReport> {
    let bytes = std::fs::read(path)
        .map_err(|e| AxilError::plugin(format!("reading {}: {e}", path.display())))?;
    let index =
        decode_index(&bytes).map_err(|e| AxilError::plugin(format!("SCIP decode failed: {e}")))?;
    let mut report = IngestReport {
        applied: false,
        ..Default::default()
    };
    if let Some(meta) = &index.metadata {
        if let Some(tool) = &meta.tool_info {
            report.indexer_name = tool.name.clone();
            report.indexer_version = tool.version.clone();
        }
    }
    report.document_count = index.documents.len();
    let mut syms = 0usize;
    for doc in &index.documents {
        syms += doc.symbols.len();
    }
    syms += index.external_symbols.len();
    report.symbol_count = syms;
    Ok(report)
}

// ── --watch stabilization gate ──────────────────────────────────────

/// Wait until `path` has been stable (same size and mtime) for the
/// given stabilization window. Returns `Ok(true)` when stable, or
/// `Ok(false)` if the file kept changing across the check window.
///
/// Never relies on temp-file-then-rename atomicity — only on the file
/// being quiescent for long enough that a full protobuf has almost
/// certainly landed.
pub fn wait_for_stable(path: &Path, timeout: std::time::Duration) -> Result<bool> {
    let start = std::time::Instant::now();
    let mut last: Option<(u64, SystemTime)> = None;
    let mut stable_checks = 0usize;
    while start.elapsed() < timeout {
        let md = match std::fs::metadata(path) {
            Ok(md) => md,
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
        };
        let snap = (md.len(), md.modified().unwrap_or(SystemTime::now()));
        if last == Some(snap) {
            stable_checks += 1;
            // Need two consecutive stable observations across +500ms and
            // +1500ms to call it stable.
            if stable_checks >= 2 {
                return Ok(true);
            }
        } else {
            stable_checks = 0;
            last = Some(snap);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_a_call_a_project_reference_or_nothing() {
        const CALLS: Option<&str> = Some(EDGE_CALLS);
        const REFERENCES: Option<&str> = Some(EDGE_REFERENCES);
        let core = "rust-analyzer cargo core https://github.com/rust-lang/rust/library/core";
        // (symbol, edge when the project defines it, edge when it doesn't)
        for (symbol, inside, outside) in [
            ("rust-analyzer cargo app 0.1.0 auth/login().", CALLS, CALLS),
            (
                "scip-typescript npm app 1.0.0 src/`a.ts`/f(+1).",
                CALLS,
                CALLS,
            ),
            (
                "scip-python python app 1.0 `app.auth`/User#login().",
                CALLS,
                CALLS,
            ),
            (
                &format!("{core} result/impl#[`Result<T, E>`]unwrap()."),
                CALLS,
                CALLS,
            ),
            (&format!("{core} macros/assert_eq!"), CALLS, CALLS),
            ("rust-analyzer cargo app 0.1.0 user/User#", REFERENCES, None),
            (&format!("{core} option/Option#Some#"), REFERENCES, None),
            (
                "rust-analyzer cargo app 0.1.0 user/User#id.",
                REFERENCES,
                None,
            ),
            // A field, whatever its quoted name looks like.
            (
                "scip-typescript npm app 1.0.0 src/`a.ts`/T#`f()`.",
                REFERENCES,
                None,
            ),
            (
                "scip-typescript npm app 1.0.0 src/`a.ts`/T#`f().`.",
                REFERENCES,
                None,
            ),
            ("rust-analyzer cargo app 0.1.0 crate/", None, None),
            (&format!("{core} macros/builtin/test:"), REFERENCES, None),
            (
                "scip-python python app 1.0 `app.auth`/login().(user)",
                None,
                None,
            ),
            ("rust-analyzer cargo app 0.1.0 id/Id#[T]", None, None),
            ("local 3", None, None),
            ("local f().", None, None),
            ("", None, None),
        ] {
            assert_eq!(reference_edge(symbol, true), inside, "inside: {symbol}");
            assert_eq!(reference_edge(symbol, false), outside, "outside: {symbol}");
        }
    }

    #[test]
    fn the_enclosing_definition_is_the_tightest_and_then_the_first() {
        let mut state = 7u64;
        let mut below = |n: u64| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) % n) as i32
        };
        for _ in 0..300 {
            let definitions: Vec<proto::Occurrence> = (0..below(7))
                .map(|_| {
                    let (line, column) = (below(6), below(4));
                    let range = match below(3) {
                        0 => vec![line, column, column + below(4)],
                        1 => vec![line, column, line + below(4), below(4)],
                        _ => vec![],
                    };
                    let mut definition = proto::Occurrence::default();
                    match below(2) {
                        0 => definition.range = range,
                        _ => definition.enclosing_range = range,
                    }
                    definition
                })
                .collect();
            let definitions: Vec<(&proto::Occurrence, RecordId)> =
                definitions.iter().map(|d| (d, RecordId::new())).collect();
            let enclosing = EnclosingDefinitions::new(&definitions);
            for line in 0..10 {
                for column in 0..8 {
                    let mut expected: Option<(i64, &RecordId)> = None;
                    for (definition, id) in &definitions {
                        let span = range_span(&definition.enclosing_range)
                            .or_else(|| range_span(&definition.range));
                        let Some((start, end, width)) = span else {
                            continue;
                        };
                        let encloses = start <= (line, column) && (line, column) < end;
                        if encloses && expected.is_none_or(|(tightest, _)| width < tightest) {
                            expected = Some((width, id));
                        }
                    }
                    let needle = proto::Occurrence {
                        range: vec![line, column, column + 1],
                        ..Default::default()
                    };
                    assert_eq!(enclosing.around(&needle), expected.map(|(_, id)| id));
                }
            }
        }
    }
}
