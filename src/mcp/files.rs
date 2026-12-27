//! The `file_search` tool: questions about the documents that were added with
//! `axil files add`.
//!
//! Only a memory with documents serves it. Every tool costs the model tokens
//! in every request, and this one is of no use without them.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::bundle::{document_embedder, document_library, has_document_model};
use crate::files::Question;
use crate::mcp::protocol::{ToolCallResult, ToolDefinition};
use crate::plugin::TextEmbedder;
use crate::Axil;

pub(super) const NAME: &str = "file_search";

/// The model, which takes a second to load, kept from the first question on.
static EMBEDDER: Mutex<Option<Arc<dyn TextEmbedder>>> = Mutex::new(None);

pub(super) fn is_served(db: &Axil) -> bool {
    document_library(db.path()).exists()
}

pub(super) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: NAME.into(),
        description: "Search the user's documents (PDF, Word, Excel, PowerPoint, HTML, CSV, text) for what they say about a question, in any language. Each hit has its `source` (file with page, slide, sheet and rows, or lines) and `text`: answer from the text only, and name the source.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "What to look for, as a question or in key words"},
                "limit": {"type": "integer", "description": "Most hits (default 5)", "default": 5},
                "file": {"type": "string", "description": "Only in files with this in their path"},
                "max_tokens": {"type": "integer", "description": "Stop before the hits have more tokens than this"}
            },
            "required": ["question"]
        }),
    }
}

pub(super) fn search(db: &Axil, args: &Value) -> ToolCallResult {
    search_with(db, args, embedder)
}

fn search_with(
    db: &Axil,
    args: &Value,
    embedder: impl FnOnce() -> crate::Result<Option<Arc<dyn TextEmbedder>>>,
) -> ToolCallResult {
    let Some(text) = args.get("question").and_then(Value::as_str) else {
        return ToolCallResult::error("missing required parameter: question");
    };
    let library = document_library(db.path());
    if !library.exists() {
        return ToolCallResult::error(
            "no documents were added: `axil files add <folder>` reads those in a folder",
        );
    }
    let number = |name: &str| args.get(name).and_then(Value::as_u64).map(|n| n as usize);
    let question = Question {
        text,
        limit: number("limit").unwrap_or(5),
        file: args.get("file").and_then(Value::as_str),
        bytes: number("max_tokens").map(|tokens| tokens.saturating_mul(4)),
    };
    let found = embedder().and_then(|e| library.search(&question, e.as_deref()));
    match found.map(serde_json::to_value) {
        Ok(Ok(answers)) => ToolCallResult::json(&answers),
        Ok(Err(e)) => ToolCallResult::error(e.to_string()),
        Err(e) => ToolCallResult::error(format!("{NAME} failed: {e}")),
    }
}

/// `None` where the model isn't installed: a question is no moment to download
/// it.
fn embedder() -> crate::Result<Option<Arc<dyn TextEmbedder>>> {
    let mut kept = EMBEDDER.lock().unwrap_or_else(|e| e.into_inner());
    if kept.is_none() && has_document_model() {
        *kept = Some(document_embedder()?);
    }
    Ok(kept.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tools::dispatch;

    #[test]
    fn a_memory_without_documents_has_no_such_tool() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("memory.axil")).build().unwrap();
        assert!(!is_served(&db));
        let found = dispatch(&db, NAME, &json!({ "question": "x" }));
        assert_eq!(found.is_error, Some(true));
        assert!(found.content[0].text.contains("axil files add"));
        // Asking makes no database.
        assert!(!is_served(&db));
    }

    #[test]
    fn a_question_finds_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.axil");
        let page = dir.path().join("a.md");
        std::fs::write(&page, "# Port\n\nThe quay opens at seven.").unwrap();
        let other = dir.path().join("b.md");
        std::fs::write(&other, "Boats leave the quay at nine.").unwrap();
        let library = document_library(&path);
        library.add(&[page, other]).unwrap();
        library.sync(&mut |_| {}).unwrap();
        let db = Axil::open(path).build().unwrap();
        assert!(is_served(&db));
        assert_eq!(
            dispatch(&db, NAME, &json!({})).content[0].text,
            "missing required parameter: question"
        );
        let ask = |args: Value| {
            let answer = search_with(&db, &args, || Ok(None));
            (answer.is_error, answer.content[0].text.clone())
        };
        let all = json!({ "question": "quay", "limit": 2, "max_tokens": 1000 });
        let (is_error, answers) = ask(all);
        assert_eq!(is_error, None, "{answers}");
        let answers: Value = serde_json::from_str(&answers).unwrap();
        assert_eq!(answers["hits"].as_array().unwrap().len(), 2);
        let sources = |hit: usize| answers["hits"][hit]["source"].as_str().unwrap();
        assert!([sources(0), sources(1)].contains(&"a.md, lines 1-3"));
        for less in [json!({ "limit": 1 }), json!({ "max_tokens": 1 })] {
            let mut args = json!({ "question": "quay" });
            args.as_object_mut()
                .unwrap()
                .extend(less.as_object().unwrap().clone());
            let answers: Value = serde_json::from_str(&ask(args).1).unwrap();
            assert_eq!(answers["hits"].as_array().unwrap().len(), 1);
        }
        let (_, one) = ask(json!({ "question": "quay", "file": "B.MD" }));
        let one: Value = serde_json::from_str(&one).unwrap();
        assert_eq!(
            (&one["documents"], &one["hits"][0]["source"]),
            (&json!(1), &json!("b.md, line 1"))
        );
        assert_eq!(
            ask(json!({ "question": "quay", "file": "nowhere" })).0,
            Some(true)
        );
    }
}
