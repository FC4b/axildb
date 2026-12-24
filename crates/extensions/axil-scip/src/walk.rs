//! From a symbol to the code around it.

use std::collections::{HashSet, VecDeque};

use axil_core::{Direction, GraphIndex, RecordId, Result};

use crate::{EDGE_DEFINED_IN, EDGE_IMPORTS};

/// A node of the code graph that a walk came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reached {
    pub id: RecordId,
    /// How many edges it is away from where the walk started.
    pub depth: usize,
    /// The type of the edge that led to it. `None` where the walk started.
    pub via: Option<String>,
    /// The `confidence` of that edge.
    pub confidence: String,
}

/// The nodes within `depth` edges of `starts`, the nearest first, each once.
/// The walk follows edges of `edge_types` in both directions.
///
/// It comes to symbols from outside the project, but does not go through
/// them: two functions have nothing in common for both calling `unwrap`. It
/// does start at one, as then its callers are what was asked for.
pub fn neighborhood(
    graph: &dyn GraphIndex,
    starts: &[RecordId],
    edge_types: &[&str],
    depth: usize,
) -> Result<Vec<Reached>> {
    let mut seen: HashSet<RecordId> = HashSet::new();
    let mut reached: Vec<Reached> = Vec::new();
    let mut next: VecDeque<Reached> = VecDeque::new();
    for id in starts {
        if seen.insert(id.clone()) {
            next.push_back(Reached {
                id: id.clone(),
                depth: 0,
                via: None,
                confidence: "direct".to_string(),
            });
        }
    }
    while let Some(node) = next.pop_front() {
        if node.depth < depth && may_pass(graph, &node)? {
            for edge_type in edge_types {
                let mut edges = graph.edges(node.id.clone(), Some(edge_type), Direction::Both)?;
                // An index gives them in any order. Whoever takes only the
                // first of the nodes should get the same ones every time.
                edges.sort_by(|a, b| a.id.cmp(&b.id));
                for edge in edges {
                    let other = if edge.from == node.id {
                        edge.to
                    } else {
                        edge.from
                    };
                    if !seen.insert(other.clone()) {
                        continue;
                    }
                    let confidence = edge.properties.get("confidence");
                    next.push_back(Reached {
                        id: other,
                        depth: node.depth + 1,
                        via: Some(edge.edge_type),
                        confidence: confidence
                            .and_then(|c| c.as_str())
                            .unwrap_or("direct")
                            .to_string(),
                    });
                }
            }
        }
        reached.push(node);
    }
    Ok(reached)
}

/// Whether a walk goes on from here: from where it started, from a file, and
/// from a symbol of which the graph knows the file.
fn may_pass(graph: &dyn GraphIndex, node: &Reached) -> Result<bool> {
    let by_a_file = |via: &str| via == EDGE_DEFINED_IN || via == EDGE_IMPORTS;
    if node.via.as_deref().is_none_or(by_a_file) {
        return Ok(true);
    }
    let files = graph.neighbors(node.id.clone(), Some(EDGE_DEFINED_IN), Direction::Out)?;
    Ok(!files.is_empty())
}
