//! The tools `file_search` and `file_table`: questions about the documents that
//! were added with `axil files add`, and calculations with their tables.
//!
//! Only a memory with documents serves them. Every tool costs the model tokens
//! in every request, and these are of no use without documents.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::bundle::{document_embedder, document_library, has_document_model};
use crate::files::{self, Calculation, Question};
use crate::mcp::protocol::{ToolCallResult, ToolDefinition};
use crate::plugin::TextEmbedder;
use crate::Axil;

pub(super) const SEARCH: &str = "file_search";
pub(super) const TABLE: &str = "file_table";

const NONE_ADDED: &str =
    "no documents were added: `axil files add <folder>` reads those in a folder";

/// The model, which takes a second to load, kept from the first question on.
static EMBEDDER: Mutex<Option<Arc<dyn TextEmbedder>>> = Mutex::new(None);

pub(super) fn is_served(db: &Axil) -> bool {
    document_library(db.path()).exists()
}

pub(super) fn definitions() -> [ToolDefinition; 2] {
    [search_definition(), table_definition()]
}

fn table_definition() -> ToolDefinition {
    let columns =
        |what: &str| json!({"type": "array", "items": {"type": "string"}, "description": what});
    ToolDefinition {
        name: TABLE.into(),
        description: "Calculate with the rows of tables in the user's documents (Excel, CSV, Word, HTML, slides; not PDF). Use it for totals, averages, counts and lists of rows: never add up numbers from file_search. Call it with `file` alone first to see the tables and their columns. The result names the rows it is from; read its `notes`.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "file": {"type": "string", "description": "A part of the path; several files are taken together"},
                "sheet": {"type": "string", "description": "Only this sheet, or `table 2` or `slide 5`"},
                "header": {"type": "integer", "description": "The row with the column names, if the wrong one was taken"},
                "where": columns("Conditions that must all hold: `City = Lyon`, `Unit price >= 12.5`, `Date = 2025-03`, `Name contains ltd`; 20 % is written `20`"),
                "sum": columns("Columns to add up"),
                "average": columns("Columns to average"),
                "min": columns("Smallest number or first date"),
                "max": columns("Largest number or last date"),
                "by": columns("One result for each value of a column; `Date:month`, `Date:year`"),
                "limit": {"type": "integer", "description": "Most results or rows (default 20)", "default": 20}
            },
            "required": ["file"]
        }),
    }
}

pub(super) fn table(db: &Axil, args: &Value) -> ToolCallResult {
    let text = |name: &str| args.get(name).and_then(Value::as_str).map(str::to_owned);
    let Some(file) = text("file") else {
        return ToolCallResult::error("missing required parameter: file");
    };
    let library = document_library(db.path());
    if !library.exists() {
        return ToolCallResult::error(NONE_ADDED);
    }
    // One column is often given as a text and not as a list.
    let list = |name: &str| match args.get(name) {
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(all)) => {
            let all = all.iter().filter_map(Value::as_str);
            all.map(str::to_owned).collect()
        }
        _ => Vec::new(),
    };
    let number = |name: &str| args.get(name).and_then(Value::as_u64);
    let what = Calculation {
        sheet: text("sheet"),
        header: number("header").and_then(|n| n.try_into().ok()),
        filter: list("where"),
        sum: list("sum"),
        average: list("average"),
        min: list("min"),
        max: list("max"),
        by: list("by"),
        limit: number("limit").unwrap_or(20) as usize,
    };
    let done = library.files_with(&file).and_then(|files| {
        if files.is_empty() {
            let why = format!("no document has {file:?} in its path");
            return Err(crate::AxilError::InvalidQuery(why));
        }
        Ok(match what.is_empty() {
            true => serde_json::to_value(files::describe(&files, &what)?)?,
            false => serde_json::to_value(files::calculate(&files, &what)?)?,
        })
    });
    match done {
        Ok(done) => ToolCallResult::json(&done),
        Err(e) => ToolCallResult::error(e.to_string()),
    }
}

fn search_definition() -> ToolDefinition {
    ToolDefinition {
        name: SEARCH.into(),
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
        return ToolCallResult::error(NONE_ADDED);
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
        Err(e) => ToolCallResult::error(format!("{SEARCH} failed: {e}")),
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
        let found = dispatch(&db, SEARCH, &json!({ "question": "x" }));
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
            dispatch(&db, SEARCH, &json!({})).content[0].text,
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

    #[test]
    fn a_table_is_described_and_calculated_with() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.axil");
        let fees = dir.path().join("fees.csv");
        std::fs::write(&fees, "Quay,Fee\nLow,3\nHigh,4.5\nLow,2\n").unwrap();
        let library = document_library(&path);
        library.add(&[fees]).unwrap();
        library.sync(&mut |_| {}).unwrap();
        let db = Axil::open(path).build().unwrap();
        let ask = |args: Value| {
            let answer = dispatch(&db, TABLE, &args);
            let text = answer.content[0].text.clone();
            match answer.is_error {
                Some(true) => json!(text),
                _ => serde_json::from_str(&text).unwrap(),
            }
        };
        let tables = ask(json!({ "file": "FEES" }));
        assert_eq!(tables[0]["columns"][1]["name"], "Fee");
        let all = json!({ "file": "fees", "sum": "Fee", "by": ["Quay"], "where": ["Fee > 2"], "limit": 1 });
        let done = ask(all);
        assert_eq!(
            done["results"],
            json!([{ "by": { "Quay": "High" }, "rows": 1, "sum": { "Fee": 4.5 } }])
        );
        assert_eq!(
            (&done["groups"], &done["from"][0]["rows"]),
            (&json!(2), &json!("2-3"))
        );
        assert!(ask(json!({ "file": "fees", "sum": ["Tax"] }))
            .as_str()
            .unwrap()
            .contains("Quay, Fee"));
        assert!(ask(json!({ "file": "nowhere" }))
            .as_str()
            .unwrap()
            .contains("nowhere"));
        assert!(ask(json!({})).as_str().unwrap().contains("file"));
    }
}
