//! Whether a symbol of the code graph is one thing or several.

use std::collections::HashSet;

use serde_json::Value;

use crate::{Axil, Direction, RecordId, Result};

/// In how many files a symbol is defined, by its `defined_in` edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefinedIn {
    /// No file the graph knows of: it is from outside the project, or no
    /// symbol at all.
    Nowhere,
    OneFile,
    /// It may be another thing in each of them.
    ///
    /// Cargo makes a crate of every test file, example and build script, but
    /// rust-analyzer names what is in them after the package alone. So `main`,
    /// or a helper that several test files each have for themselves, is one
    /// symbol. It has the edges of all that go by the name, and nothing tells
    /// whose an edge is: what follows them gets from one file into another
    /// that has nothing to do with it.
    SeveralFiles,
}

/// Where the symbol with this `_entities` row is defined. A file that has two
/// rows, the indexer's and one that a SCIP ingest made, is still one.
pub fn defined_in(db: &Axil, symbol: &RecordId) -> Result<DefinedIn> {
    let Some(graph) = db.graph_index_ref() else {
        return Ok(DefinedIn::Nowhere);
    };
    let files = graph.neighbors(symbol.clone(), Some("defined_in"), Direction::Out)?;
    let files: HashSet<RecordId> = files.into_iter().collect();
    // Nearly always. The rows only have to be read to compare them.
    match files.len() {
        0 => return Ok(DefinedIn::Nowhere),
        1 => return Ok(DefinedIn::OneFile),
        _ => {}
    }
    let mut first: Option<String> = None;
    for file in files {
        let row = db.get(&file)?;
        let path = row.as_ref().and_then(|row| row.data.get("path"));
        let Some(path) = path.and_then(Value::as_str) else {
            continue;
        };
        // Older versions stored it as Windows has it.
        let mut path = path.replace('\\', "/");
        if cfg!(windows) {
            path.make_ascii_lowercase();
        }
        match &first {
            Some(first) if *first != path => return Ok(DefinedIn::SeveralFiles),
            _ => first = Some(path),
        }
    }
    Ok(DefinedIn::OneFile)
}
