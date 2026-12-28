//! MCP tool definitions and dispatch for Axil.

use serde_json::{json, Value};

use crate::{Axil, RecordId};

use crate::mcp::protocol::{ToolCallResult, ToolDefinition};

/// Return all available MCP tool definitions.
pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "recall".into(),
            description: "Semantic + graph + time-based recall of past context, ranked by vector similarity blended with recency. Expand a hit with `get`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query text"
                    },
                    "top_k": {
                        "type": "integer",
                        "description": "Number of results to return (default: 5)",
                        "default": 5
                    },
                    "table": {
                        "type": "string",
                        "description": "Filter by table name"
                    },
                    "type": {
                        "type": "string",
                        "description": "Only records whose data.type equals this (case-insensitive)"
                    },
                    "across": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Fan out to these .axil-workspace.toml members ([\"*\"] = all), applying each one's read consent; hits carry `source_member`, `source_member_id`, `source_record_id`"
                    },
                    "strict_consent": {
                        "type": "boolean",
                        "description": "When `across` is set, drop workspace-scoped records at remote siblings (default: false)",
                        "default": false
                    }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "store".into(),
            description: "Insert a record with optional auto-embedding of specified fields.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "table": {
                        "type": "string",
                        "description": "Table name"
                    },
                    "data": {
                        "type": "object",
                        "description": "JSON data to store"
                    },
                    "embed_fields": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Fields to auto-embed after insert"
                    }
                },
                "required": ["table", "data"]
            }),
        },
        ToolDefinition {
            name: "link".into(),
            description: "Create a graph edge between two records.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "from": {
                        "type": "string",
                        "description": "Source record ID"
                    },
                    "edge_type": {
                        "type": "string",
                        "description": "Edge type label"
                    },
                    "to": {
                        "type": "string",
                        "description": "Target record ID"
                    },
                    "props": {
                        "type": "object",
                        "description": "Optional properties for the edge"
                    }
                },
                "required": ["from", "edge_type", "to"]
            }),
        },
        ToolDefinition {
            name: "search".into(),
            description: "Full-text search across all indexed fields.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results (default: 10)",
                        "default": 10
                    }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "query_history".into(),
            description: "Time-based query of past records. Filter by date range and table.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "after": {
                        "type": "string",
                        "description": "ISO 8601 datetime — only include records after this time"
                    },
                    "before": {
                        "type": "string",
                        "description": "ISO 8601 datetime — only include records before this time"
                    },
                    "table": {
                        "type": "string",
                        "description": "Filter by table name. When omitted, non-internal tables are scanned up to a bounded cap."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max records to return (default: 50)",
                        "default": 50
                    }
                }
            }),
        },
        ToolDefinition {
            name: "get".into(),
            description: "Get a single record by ID.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Record ID"
                    }
                },
                "required": ["id"]
            }),
        },
        ToolDefinition {
            name: "list".into(),
            description: "List records in a table.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "table": {
                        "type": "string",
                        "description": "Table name"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results (default: 50)",
                        "default": 50
                    }
                },
                "required": ["table"]
            }),
        },
        ToolDefinition {
            name: "delete".into(),
            description: "Delete a record by ID.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Record ID"
                    }
                },
                "required": ["id"]
            }),
        },
        ToolDefinition {
            name: "query".into(),
            description: "Query a table with typed field predicates, ordering, and pagination. The `where` string mirrors the CLI `--where` syntax: conditions joined by AND (case-insensitive), operators `= != > < >= <= contains`, quoted values ('x' or \"x\") forced to strings, unquoted numbers compared numerically. Flat top-level fields only — no OR, parentheses, or nested dot-paths.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "table": {
                        "type": "string",
                        "description": "Table name"
                    },
                    "where": {
                        "type": "string",
                        "description": "Filter expression, e.g. \"oos_sharpe > 0.3 AND family = 'meanrev'\""
                    },
                    "order_by": {
                        "type": "string",
                        "description": "Sort field"
                    },
                    "direction": {
                        "type": "string",
                        "description": "Sort direction: asc (default) or desc",
                        "default": "asc"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results"
                    },
                    "offset": {
                        "type": "integer",
                        "description": "Offset for pagination"
                    }
                },
                "required": ["table"]
            }),
        },
        #[cfg(feature = "ql")]
        ToolDefinition {
            name: "aggregate".into(),
            description: "Aggregate a table: count / avg / min / max / sum, optionally grouped. `metrics` is an array of specs — \"count\", \"avg(field)\", \"min(field)\", \"max(field)\", \"sum(field)\". `where` uses the same syntax as the `query` tool. Non-numeric or missing values are skipped for avg/min/max/sum and reported per group as `skipped`. Returns {table, group_by, groups:[{group, count, ...}], total_rows}.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "table": {
                        "type": "string",
                        "description": "Table name"
                    },
                    "metrics": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Metric specs: count, avg(field), min(field), max(field), sum(field)"
                    },
                    "group_by": {
                        "type": "string",
                        "description": "Group results by this field's value (missing → null group)"
                    },
                    "where": {
                        "type": "string",
                        "description": "Filter expression, e.g. \"oos_sharpe > 0.3 AND family = 'meanrev'\""
                    },
                    "include_archived": {
                        "type": "boolean",
                        "description": "Include archived records (excluded by default)",
                        "default": false
                    }
                },
                "required": ["table"]
            }),
        },
        ToolDefinition {
            name: "add_vector".into(),
            description: "Attach a pre-computed raw vector to an existing record. `space` targets a named vector space (`<db>.axil.vec.<name>`, own dimension) — omit for the default space. The space is created lazily on first write, binding the vector's length as its dimension.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Record ID to attach the vector to"
                    },
                    "vector": {
                        "type": "array",
                        "items": { "type": "number" },
                        "description": "Vector as an array of floats"
                    },
                    "space": {
                        "type": "string",
                        "description": "Named vector space ([a-z0-9_-]{1,32}); omit for the default space"
                    }
                },
                "required": ["id", "vector"]
            }),
        },
        ToolDefinition {
            name: "similar".into(),
            description: "Find records with vectors similar to a query. Provide `vector` (array of floats) or `id` (uses that record's stored vector, excluding it from results). `threshold` filters to score >= F (near-dup detection). `space` targets a named vector space.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "vector": {
                        "type": "array",
                        "items": { "type": "number" },
                        "description": "Query vector (mutually exclusive with id)"
                    },
                    "id": {
                        "type": "string",
                        "description": "Use this record's stored vector as the query (excluded from results)"
                    },
                    "space": {
                        "type": "string",
                        "description": "Named vector space ([a-z0-9_-]{1,32}); omit for the default space"
                    },
                    "top_k": {
                        "type": "integer",
                        "description": "Number of results (default: 5)",
                        "default": 5
                    },
                    "threshold": {
                        "type": "number",
                        "description": "Only return results scoring >= this cosine similarity"
                    }
                }
            }),
        },
        ToolDefinition {
            name: "lineage".into(),
            description: "Walk a derivation chain over graph edges (default `derived_from`). `direction` = ancestors (follow OUT edges, root-first: what each node was derived from), descendants (IN edges: what was derived from the node), or both. Returns a hop list with per-hop selected `fields` and numeric `delta` vs its parent hop (the node on the other end of the discovering edge). Create edges with `link A derived_from B --props '{\"mutation\":\"…\"}'`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Root record ID"
                    },
                    "edge_type": {
                        "type": "string",
                        "description": "Edge type to follow (default: derived_from)",
                        "default": "derived_from"
                    },
                    "direction": {
                        "type": "string",
                        "description": "ancestors | descendants | both (default: ancestors)",
                        "default": "ancestors"
                    },
                    "max_depth": {
                        "type": "integer",
                        "description": "Maximum hops from the root (default: 20)",
                        "default": 20
                    },
                    "fields": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "record.data keys to include per hop (and to diff for delta); omit for all fields"
                    }
                },
                "required": ["id"]
            }),
        },

        // ─── Intent-native writes (Track B) ─────────────────────────
        ToolDefinition {
            name: "remember_decision".into(),
            description: "Record an architectural or implementation decision. Auto-embeds, auto-supersedes, and dedupes by (agent_id, external_id) or 5-minute content hash.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "summary":     {"type": "string", "description": "What was decided"},
                    "reason":      {"type": "string", "description": "Why this path was chosen"},
                    "files":       {"type": "array", "items": {"type": "string"}, "description": "Files affected"},
                    "agent_id":    {"type": "string", "description": "Agent identifier (pairs with external_id for idempotency)"},
                    "external_id": {"type": "string", "description": "Caller-supplied idempotency key"},
                    "force_new":   {"type": "boolean", "description": "Bypass dedup to force a fresh record", "default": false}
                },
                "required": ["summary"]
            }),
        },
        ToolDefinition {
            name: "remember_error".into(),
            description: "Record an error, optionally with root cause and fix. Same idempotency rules as remember_decision.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "error":       {"type": "string", "description": "What went wrong"},
                    "root_cause":  {"type": "string"},
                    "fix":         {"type": "string"},
                    "files":       {"type": "array", "items": {"type": "string"}},
                    "agent_id":    {"type": "string"},
                    "external_id": {"type": "string"},
                    "force_new":   {"type": "boolean", "default": false}
                },
                "required": ["error"]
            }),
        },
        ToolDefinition {
            name: "resolve_error".into(),
            description: "Mark an error (from remember_error) resolved so open-error views stop listing it, or reopen it. Pass the record that fixed it as `by`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "error_id": {"type": "string", "description": "ID of the errors record"},
                    "by":       {"type": "string", "description": "ID of the record that fixed it"},
                    "note":     {"type": "string", "description": "How it was resolved"},
                    "reopen":   {"type": "boolean", "default": false}
                },
                "required": ["error_id"]
            }),
        },
        ToolDefinition {
            name: "set_preference".into(),
            description: "Set a user preference. Overwrites by key; previous value is kept on the new record as _previous_value for lightweight audit.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key":   {"type": "string"},
                    "value": {"description": "Any JSON value (string, number, object, array)"}
                },
                "required": ["key", "value"]
            }),
        },
        ToolDefinition {
            name: "close_session".into(),
            description: "Mark a session as closed with an optional summary. Idempotent by id — a repeated call returns the existing closed session.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id":      {"type": "string"},
                    "summary": {"type": "string"}
                },
                "required": ["id"]
            }),
        },

        // ─── Structural code recall ─────────────────────────────────
        ToolDefinition {
            name: "code_search".into(),
            description: "Search structural code proxies and return compact pointers (path, line, symbol, breadcrumb, canonical_id). Smaller and more actionable than `recall` for code-shaped queries because raw source is never returned.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"},
                    "top_k": {"type": "integer", "description": "Number of results (default 5)", "default": 5}
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "code_context".into(),
            description: "Assemble a coding-task context block within a token budget. Groups results into `relevant_code` (proxy pointers), `related_memories` (memories whose `code_refs` point at matched proxies), `relevant_modules`, `similar_context`, `active_rules`, `recent_changes`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task":   {"type": "string", "description": "Task description / question"},
                    "budget": {"type": "integer", "description": "Token budget. Omit to auto-size by indexed repo size (tiny→1500, large monorepo→4000, capped)."}
                },
                "required": ["task"]
            }),
        },

        // `dep_docs` / `deps_status` are provided by `DocsExtension`
        // `handle_tools_list` overlays the Extension
        // surface onto this static list, and `dispatch` routes them
        // through `dispatch_mcp` before reaching the hardcoded match
        // below. No hardcoded entry needed here.

        // ─── Boot contract (Track C) ────────────────────────────────
        ToolDefinition {
            name: "boot".into(),
            description: format!(
                "Start a session here. Returns a BootContext (schema_version \"{}\"): scope, constraints, active_failures (open errors), recent_decisions, then open_threads, preferences, confidence_notes, filled in that order until the budget is spent. Each row is one `id · age · status · summary` string (expand with `get`); omitted_by_section names what was cut.",
                crate::BOOT_SCHEMA_VERSION
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "budget": {"type": "integer", "description": format!("Token budget, estimated as bytes/4 (default {})", crate::DEFAULT_TOKEN_BUDGET)},
                    "topic":  {"type": "string", "description": "Optional topic for focused recall"},
                    "scope":  {"type": "array", "items": {"type": "string"}, "description": "Scope filter"}
                }
            }),
        },
        // ─── Read-only census + light health ────────────────────────
        ToolDefinition {
            name: "inspect".into(),
            description: "Read-only overview of what kinds of memory this brain holds and whether it is healthy. Returns a per-record-type census (e.g. decisions, errors, sessions; all internal bookkeeping tables collapse into one `_internal` bucket) plus a light health verdict (`ok`/`warning`/`error`) drawn from the same checks as `axil doctor`. Performs zero writes — use it when you only have MCP access and can't shell out to `axil tables`/`axil doctor`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        // ─── Pull-based cross-agent delta (event-log feature only) ───
        #[cfg(feature = "event-log")]
        ToolDefinition {
            name: "recall_delta".into(),
            description: "Pull committed semantic events that happened after a cursor, oldest first. Surfaces high-signal cross-agent changes — a belief was revised, a decision superseded, an error fixed, a checkpoint written — so a second agent can ask 'what changed since I last looked' without re-scanning. Each event carries a monotonic `cursor`; pass the response's `next_cursor` back in as `since_cursor` to resume (it advances past events `exclude_agent` dropped, so an all-excluded page still moves forward). `exclude_agent` drops events written by that agent (e.g. skip your own). Returns committed facts only — it does not read record bodies and does not relax cross-agent session isolation; resolve a returned `record_id` through the normal access path.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "since_cursor": {"type": "string", "description": "Return only events strictly after this cursor. Omit to read from the oldest retained event."},
                    "exclude_agent": {"type": "string", "description": "Drop events tagged with this agent_id (e.g. your own)."},
                    "limit": {"type": "integer", "description": "Max events to return (default 50)."}
                }
            }),
        },
    ]
}

/// Tools that never change database state, so the server may run them
/// concurrently with one another. Every other tool — including anything a
/// plugin adds — is serialized against all other requests. A name belongs here
/// only if neither its built-in handler nor the Extension that claims it
/// writes; `cache_get`, for instance, stays out because it evicts expired
/// entries as it reads.
const READ_ONLY_TOOLS: &[&str] = &[
    "recall",
    "search",
    "query_history",
    "get",
    "list",
    "query",
    "aggregate",
    "similar",
    "lineage",
    "boot",
    "inspect",
    "recall_delta",
    "code_search",
    "code_context",
    "dep_docs",
    "deps_status",
    "checkpoint_show",
];

/// Whether calling `tool_name` with `args` leaves every database untouched,
/// so it may overlap with other read-only calls (see [`READ_ONLY_TOOLS`]).
///
/// `recall` with `across` is the exception: it opens each sibling database
/// with a writable handle, and two overlapping fan-outs would contend for the
/// same single-writer locks.
pub(crate) fn is_read_only_call(tool_name: &str, args: &Value) -> bool {
    if tool_name == "recall"
        && args
            .get("across")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    {
        return false;
    }
    READ_ONLY_TOOLS.contains(&tool_name)
}

/// Dispatch a tool call to the appropriate handler.
///
/// before the hard-coded match, try every registered
/// Extension's [`crate::Extension::handle_mcp`]. If a registered
/// Extension claims the tool and returns `Dispatch::Handled(value)`,
/// surface that value as the tool result. Path C semantics: Extensions
/// that return `Dispatch::NotHandled` (or aren't registered) fall
/// through to the hard-coded handlers below.
pub fn dispatch(db: &Axil, tool_name: &str, args: &Value) -> ToolCallResult {
    // Extension dispatch first.
    let call = crate::McpCall {
        tool: tool_name.to_string(),
        params: args.clone(),
    };
    match crate::dispatch_mcp(db, &db.extensions(), &call) {
        Ok(crate::Dispatch::Handled(value)) => return ToolCallResult::json(&value),
        Ok(crate::Dispatch::NotHandled) => {
            // Fall through to hardcoded handlers.
        }
        Err(e) => return ToolCallResult::error(format!("{tool_name} dispatch failed: {e}")),
    }

    match tool_name {
        "recall" => handle_recall(db, args),
        "store" => handle_store(db, args),
        "link" => handle_link(db, args),
        "search" => handle_search(db, args),
        "query_history" => handle_query_history(db, args),
        "get" => handle_get(db, args),
        "list" => handle_list(db, args),
        "query" => handle_query(db, args),
        #[cfg(feature = "ql")]
        "aggregate" => handle_aggregate(db, args),
        "add_vector" => handle_add_vector(db, args),
        "similar" => handle_similar(db, args),
        "lineage" => handle_lineage(db, args),
        "delete" => handle_delete(db, args),
        "remember_decision" => handle_remember_decision(db, args),
        "remember_error" => handle_remember_error(db, args),
        "resolve_error" => handle_resolve_error(db, args),
        "set_preference" => handle_set_preference(db, args),
        "close_session" => handle_close_session(db, args),
        "boot" => handle_boot(db, args),
        "inspect" => handle_inspect(db, args),
        #[cfg(feature = "event-log")]
        "recall_delta" => handle_recall_delta(db, args),
        "code_search" => handle_code_search(db, args),
        "code_context" => handle_code_context(db, args),
        #[cfg(all(feature = "files", feature = "fts", feature = "vector"))]
        crate::mcp::files::SEARCH => crate::mcp::files::search(db, args),
        #[cfg(all(feature = "files", feature = "fts", feature = "vector"))]
        crate::mcp::files::TABLE => crate::mcp::files::table(db, args),
        #[cfg(all(feature = "files", feature = "fts", feature = "vector"))]
        crate::mcp::files::PICTURES => crate::mcp::files::pictures(db, args),
        #[cfg(all(feature = "files", feature = "fts", feature = "vector"))]
        crate::mcp::files::DONE => crate::mcp::files::picture_done(db, args),
        // `dep_docs` / `deps_status` are handled by DocsExtension via
        // `dispatch_mcp` above — no fallback arm needed.
        _ => ToolCallResult::error(format!("unknown tool: {tool_name}")),
    }
}

fn handle_code_search(db: &Axil, args: &Value) -> ToolCallResult {
    let query = match args.get("query").and_then(|v| v.as_str()) {
        Some(q) => q,
        None => return ToolCallResult::error("missing required parameter: query"),
    };
    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
    // Fetch a larger pool so non-proxy hits (project/file index records)
    // can't crowd proxies out before we filter. Mirrors the CLI
    // `code-search` behavior so MCP and CLI return the same N proxies.
    let pool = top_k.saturating_mul(5).max(15);
    match crate::indexer::recall::recall(db, query, pool) {
        Ok(results) => {
            let proxies: Vec<&crate::indexer::recall::RecallResult> = results
                .iter()
                .filter(|r| r.source == "proxy")
                .take(top_k)
                .collect();
            let v = serde_json::to_value(&proxies).unwrap_or(json!([]));
            ToolCallResult::json(&v)
        }
        Err(e) => ToolCallResult::error(format!("code_search failed: {e}")),
    }
}

fn handle_code_context(db: &Axil, args: &Value) -> ToolCallResult {
    let task = match args.get("task").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return ToolCallResult::error("missing required parameter: task"),
    };
    // Honor an explicit budget; otherwise auto-size by indexed repo size. A
    // present-but-invalid budget (negative, fractional, non-numeric) is a
    // caller error, not a cue to silently substitute the adaptive default.
    let budget = match args.get("budget") {
        None | Some(Value::Null) => crate::indexer::recall::auto_context_budget(db),
        Some(v) => match v.as_u64() {
            Some(b) => b as usize,
            None => return ToolCallResult::error("budget must be a non-negative integer"),
        },
    };
    let opts = crate::indexer::recall::ContextOptions {
        max_tokens: budget,
        task: Some(task.to_string()),
        ..Default::default()
    };
    match crate::indexer::recall::context(db, &opts) {
        Ok(value) => ToolCallResult::json(&value),
        Err(e) => ToolCallResult::error(format!("code_context failed: {e}")),
    }
}

// ─── Tool handlers ──────────────────────────────────────────────────────────

fn handle_recall(db: &Axil, args: &Value) -> ToolCallResult {
    let query = match args.get("query").and_then(|v| v.as_str()) {
        Some(q) => q,
        None => return ToolCallResult::error("missing required parameter: query"),
    };
    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
    let table = args.get("table").and_then(|v| v.as_str());
    // --type facet filter, normalized case-insensitive (matches the CLI).
    let type_filter = args
        .get("type")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_lowercase());
    let across: Vec<String> = args
        .get("across")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let strict_consent = args
        .get("strict_consent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if !across.is_empty() {
        return handle_recall_across(db, query, top_k, table, &across, strict_consent);
    }

    const TABLE_FILTER_INFLATION: usize = 5;
    let fetch_k = if table.is_some() || type_filter.is_some() {
        top_k * TABLE_FILTER_INFLATION
    } else {
        top_k
    };

    let cfg = crate::RecallConfig {
        qtc: Some(crate::scoring::QtcConfig::default()),
        // Collapse near-duplicate hits so the MCP `recall` tool
        // doesn't spend its top_k budget on restated memories, and widen k when
        // the kept top-k compresses much better than the candidate pool (a
        // diverse cluster was cut).
        dedup: crate::scoring::DedupConfig {
            enabled: true,
            completeness_widen: true,
            ..Default::default()
        },
        ..Default::default()
    };
    match db.recall(query, fetch_k, Some(cfg)) {
        Ok(results) => {
            let mut records: Vec<Value> = Vec::new();
            for result in &results {
                if records.len() >= top_k {
                    break;
                }
                if let Some(t) = table {
                    if result.record.table != t {
                        continue;
                    }
                }
                if let Some(ref tf) = type_filter {
                    let record_type = result
                        .record
                        .data
                        .get("type")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_lowercase());
                    if record_type.as_deref() != Some(tf.as_str()) {
                        continue;
                    }
                }
                let mut entry = json!({
                    "id": result.record.id.to_string(),
                    "table": result.record.table,
                    "data": result.record.data,
                    "score": result.score,
                    "created_at": result.record.created_at.to_rfc3339(),
                    "updated_at": result.record.updated_at.to_rfc3339(),
                });
                // Promote code-proxy pointer fields to top level so MCP
                // clients can use them without parsing `data`.
                if result.record.table == crate::indexer::TABLE_CODE_PROXIES {
                    promote_proxy_fields(&mut entry, &result.record.data);
                }
                records.push(entry);
            }
            // A separate block keeps the result an array for existing clients
            // while the agent still learns that recall ran without an Engine.
            db.degraded_engines()
                .iter()
                .fold(ToolCallResult::json(&json!(records)), |result, d| {
                    result.with_note(format!(
                        "warning: these results may be incomplete. {}. Fix: {}",
                        d.summary(),
                        d.fix
                    ))
                })
        }
        Err(e) => ToolCallResult::error(format!("recall failed: {e}")),
    }
}

fn promote_proxy_fields(entry: &mut Value, data: &Value) {
    let pointer_keys = [
        "proxy_id",
        "kind",
        "path",
        "symbol",
        "line_start",
        "line_end",
        "canonical_id",
        "breadcrumb",
        "source_record",
    ];
    let obj = match entry.as_object_mut() {
        Some(o) => o,
        None => return,
    };
    for key in &pointer_keys {
        if let Some(v) = data.get(*key) {
            obj.insert((*key).to_string(), v.clone());
        }
    }
}

/// Cross-project fan-out path for `recall` when `across` is supplied.
/// Mirrors the CLI `axil recall-across` semantics: open each sibling
/// with the same plugin-detection logic the MCP server uses for its
/// primary DB, apply each sibling's `read_consent` at the remote, and
/// merge results with provenance.
fn handle_recall_across(
    db: &Axil,
    query: &str,
    top_k: usize,
    table: Option<&str>,
    across: &[String],
    strict_consent: bool,
) -> ToolCallResult {
    use crate::workspace::federation::{
        fan_out, FederationRequest, MemberRecallBatch, MemberRecallRow,
    };

    let primary_path = db.path().to_path_buf();
    let manifest = match crate::workspace::discover_manifest(&primary_path) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return ToolCallResult::error(
                "no .axil-workspace.toml found for `across` fan-out — run `axil workspace init` first",
            );
        }
        Err(e) => return ToolCallResult::error(format!("manifest load failed: {e}")),
    };

    let arg = across.join(",");
    let (members, unknown) = manifest.resolve_members_arg(&arg);
    if !unknown.is_empty() && arg != "*" {
        return ToolCallResult::error(format!("unknown member(s): {}", unknown.join(",")));
    }
    if members.is_empty() {
        return ToolCallResult::error(format!("no members matched across={arg}"));
    }

    let caller_member = crate::workspace::resolve::resolve_member(
        &manifest,
        std::env::current_dir().unwrap_or_else(|_| primary_path.clone()),
    )
    .map(|r| r.member_id)
    .unwrap_or_default();
    let workspace_id = manifest.workspace.id.clone();

    let members_owned: Vec<(String, &crate::workspace::manifest::Member)> = members
        .iter()
        .map(|(label, member)| ((*label).to_string(), *member))
        .collect();

    let req = FederationRequest {
        manifest: &manifest,
        caller_workspace: workspace_id.clone(),
        caller_member,
        caller_roles: Vec::new(),
        members: members_owned,
        top_k,
        strict_consent,
    };

    let (results, warnings) = fan_out(req, |label, member, path| {
        // Opened for writing, since recall needs the member's engines: this
        // converts a member's legacy table index, after which an older axil
        // (that member's own hooks may run one) can't open it.
        let builder = crate::Axil::open(&path);
        let builder = crate::mcp::attach_detected_engines(builder)
            .map_err(|e| format!("attach plugins for {label}: {e}"))?;
        let sibling = builder.build().map_err(|e| format!("open {label}: {e}"))?;
        let cfg = crate::RecallConfig {
            qtc: Some(crate::scoring::QtcConfig::default()),
            ..Default::default()
        };
        let rows = sibling
            .recall(query, top_k.saturating_mul(3), Some(cfg))
            .map_err(|e| format!("recall on {label}: {e}"))?;
        let member_rows: Vec<MemberRecallRow> = rows
            .into_iter()
            .filter(|r| table.is_none() || table.map(|t| r.record.table == t).unwrap_or(true))
            .map(|r| {
                let read_consent: crate::workspace::consent::ReadConsent =
                    serde_json::from_value(r.record.read_consent_raw()).unwrap_or_default();
                MemberRecallRow {
                    record_id: r.record.id.to_string(),
                    record: json!({
                        "id": r.record.id.to_string(),
                        "table": r.record.table,
                        "data": r.record.data,
                        "created_at": r.record.created_at.to_rfc3339(),
                        "updated_at": r.record.updated_at.to_rfc3339(),
                    }),
                    score: r.score,
                    read_consent,
                }
            })
            .collect();
        Ok(MemberRecallBatch {
            member_label: label.to_string(),
            member_id: member.id.clone(),
            workspace_id: workspace_id.clone(),
            vector_compatible: true,
            rows: member_rows,
            warnings: Vec::new(),
        })
    });

    let rows: Vec<Value> = results
        .into_iter()
        .map(|r| {
            json!({
                "score": r.score,
                "source_workspace_id": r.source_workspace_id,
                "source_member": r.source_member_label,
                "source_member_id": r.source_member_id,
                "source_record_id": r.source_record_id,
                "record": r.record,
                "text_only_fallback": r.text_only_fallback,
            })
        })
        .collect();
    ToolCallResult::json(&json!({
        "results": rows,
        "warnings": warnings,
    }))
}

fn handle_store(db: &Axil, args: &Value) -> ToolCallResult {
    let table = match args.get("table").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return ToolCallResult::error("missing required parameter: table"),
    };
    let data = match args.get("data") {
        Some(d) => d.clone(),
        None => return ToolCallResult::error("missing required parameter: data"),
    };
    let embed_fields: Vec<&str> = args
        .get("embed_fields")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    match db.insert(table, data) {
        Ok(record) => {
            let id = record.id.clone();

            // Auto-embed requested fields.
            for field in &embed_fields {
                if let Err(e) = db.embed_field(&id, field) {
                    return ToolCallResult::error(format!(
                        "record inserted (id: {id}) but embed_field({field}) failed: {e}"
                    ));
                }
            }

            ToolCallResult::json(&json!({
                "id": id.to_string(),
                "table": record.table,
                "created_at": record.created_at.to_rfc3339(),
            }))
        }
        Err(e) => ToolCallResult::error(format!("store failed: {e}")),
    }
}

fn handle_link(db: &Axil, args: &Value) -> ToolCallResult {
    let from = match args.get("from").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: from"),
    };
    let edge_type = match args.get("edge_type").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: edge_type"),
    };
    let to = match args.get("to").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: to"),
    };
    let props = args.get("props").cloned();

    let from_id = match RecordId::from_string(from) {
        Ok(id) => id,
        Err(e) => return ToolCallResult::error(format!("invalid 'from' record ID: {e}")),
    };
    let to_id = match RecordId::from_string(to) {
        Ok(id) => id,
        Err(e) => return ToolCallResult::error(format!("invalid 'to' record ID: {e}")),
    };

    match db.relate(&from_id, edge_type, &to_id, props) {
        Ok(edge_id) => ToolCallResult::json(&json!({
            "edge_id": edge_id.to_string(),
            "from": from,
            "edge_type": edge_type,
            "to": to,
        })),
        Err(e) => ToolCallResult::error(format!("link failed: {e}")),
    }
}

fn handle_search(db: &Axil, args: &Value) -> ToolCallResult {
    let query = match args.get("query").and_then(|v| v.as_str()) {
        Some(q) => q,
        None => return ToolCallResult::error("missing required parameter: query"),
    };
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;

    match db.search_text(query, limit) {
        Ok(results) => {
            let records: Vec<Value> = results
                .iter()
                .map(|(record, score)| {
                    json!({
                        "id": record.id.to_string(),
                        "table": record.table,
                        "data": record.data,
                        "score": score,
                    })
                })
                .collect();
            ToolCallResult::json(&json!(records))
        }
        Err(e) => ToolCallResult::error(format!("search failed: {e}")),
    }
}

fn handle_query_history(db: &Axil, args: &Value) -> ToolCallResult {
    let table = args.get("table").and_then(|v| v.as_str());
    let after = args.get("after").and_then(|v| v.as_str());
    let before = args.get("before").and_then(|v| v.as_str());
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(50);

    let Some(table_name) = table else {
        let tables = match db.tables_with_counts() {
            Ok(t) => t,
            Err(e) => return ToolCallResult::error(format!("failed to list tables: {e}")),
        };

        // Top-K min-heap keyed by `created_at` string. Keeps the K newest
        // records across every non-internal table without loading the whole
        // corpus into memory. RFC3339+'Z' compares lexicographically =
        // chronologically. Wrapper struct because serde_json::Value: !Ord.
        use std::cmp::{Ordering, Reverse};
        use std::collections::BinaryHeap;
        struct TsEntry(String, Value);
        impl PartialEq for TsEntry {
            fn eq(&self, o: &Self) -> bool {
                self.0 == o.0
            }
        }
        impl Eq for TsEntry {}
        impl Ord for TsEntry {
            fn cmp(&self, o: &Self) -> Ordering {
                self.0.cmp(&o.0)
            }
        }
        impl PartialOrd for TsEntry {
            fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
                Some(self.cmp(o))
            }
        }

        let mut heap: BinaryHeap<Reverse<TsEntry>> = BinaryHeap::new();
        for (tbl, _) in &tables {
            if tbl.starts_with('_') {
                continue;
            }
            let Ok(records) = db.list(tbl) else { continue };
            for record in &records {
                if !should_include_by_time(record, after, before) {
                    continue;
                }
                let json = record_to_json(record);
                let ts = json
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if heap.len() < limit {
                    heap.push(Reverse(TsEntry(ts, json)));
                } else if let Some(Reverse(TsEntry(min_ts, _))) = heap.peek() {
                    if ts.as_str() > min_ts.as_str() {
                        heap.pop();
                        heap.push(Reverse(TsEntry(ts, json)));
                    }
                }
            }
        }
        // into_sorted_vec() ascending under Reverse = newest first under T.
        let sorted: Vec<Value> = heap
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse(TsEntry(_, v))| v)
            .collect();
        return ToolCallResult::json(&json!(sorted));
    };

    match db.list(table_name) {
        Ok(records) => {
            let mut results: Vec<Value> = records
                .iter()
                .filter(|r| should_include_by_time(r, after, before))
                .map(record_to_json)
                .collect();
            results.sort_by(|a, b| {
                let ta = a.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
                let tb = b.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
                tb.cmp(ta)
            });
            results.truncate(limit);
            ToolCallResult::json(&json!(results))
        }
        Err(e) => ToolCallResult::error(format!("query_history failed: {e}")),
    }
}

fn handle_get(db: &Axil, args: &Value) -> ToolCallResult {
    let id_str = match args.get("id").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: id"),
    };
    let id = match RecordId::from_string(id_str) {
        Ok(id) => id,
        Err(e) => return ToolCallResult::error(format!("invalid record ID: {e}")),
    };

    match db.get(&id) {
        Ok(Some(record)) => ToolCallResult::json(&record_to_json(&record)),
        Ok(None) => ToolCallResult::error(format!("record not found: {id_str}")),
        Err(e) => ToolCallResult::error(format!("get failed: {e}")),
    }
}

fn handle_list(db: &Axil, args: &Value) -> ToolCallResult {
    let table = match args.get("table").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return ToolCallResult::error("missing required parameter: table"),
    };
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50) as usize;

    match db.list(table) {
        Ok(records) => {
            let results: Vec<Value> = records.iter().take(limit).map(record_to_json).collect();
            ToolCallResult::json(&json!(results))
        }
        Err(e) => ToolCallResult::error(format!("list failed: {e}")),
    }
}

fn handle_query(db: &Axil, args: &Value) -> ToolCallResult {
    let table = match args.get("table").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return ToolCallResult::error("missing required parameter: table"),
    };
    let mut qb = db.query().table(table);

    if let Some(where_str) = args.get("where").and_then(|v| v.as_str()) {
        match parse_where_expr(where_str) {
            Ok(conds) => {
                for (field, op, value) in conds {
                    qb = qb.where_field(&field, op, value);
                }
            }
            Err(e) => return ToolCallResult::error(format!("invalid where: {e}")),
        }
    }

    if let Some(field) = args.get("order_by").and_then(|v| v.as_str()) {
        let dir = match args.get("direction").and_then(|v| v.as_str()) {
            Some(d) if d.eq_ignore_ascii_case("desc") => crate::SortDirection::Desc,
            _ => crate::SortDirection::Asc,
        };
        qb = qb.order_by(field, dir);
    }
    if let Some(n) = args.get("limit").and_then(|v| v.as_u64()) {
        qb = qb.limit(n as usize);
    }
    if let Some(n) = args.get("offset").and_then(|v| v.as_u64()) {
        qb = qb.offset(n as usize);
    }

    match qb.exec() {
        Ok(results) => {
            let records: Vec<Value> = results.iter().map(record_to_json).collect();
            ToolCallResult::json(&json!(records))
        }
        Err(e) => ToolCallResult::error(format!("query failed: {e}")),
    }
}

#[cfg(feature = "ql")]
fn handle_aggregate(db: &Axil, args: &Value) -> ToolCallResult {
    let table = match args.get("table").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return ToolCallResult::error("missing required parameter: table"),
    };

    let mut metrics: Vec<crate::ql::AggMetric> = Vec::new();
    if let Some(arr) = args.get("metrics").and_then(|v| v.as_array()) {
        for m in arr {
            let Some(spec) = m.as_str() else {
                return ToolCallResult::error("each metric must be a string");
            };
            match crate::ql::AggMetric::parse_spec(spec) {
                Ok(metric) => metrics.push(metric),
                Err(e) => return ToolCallResult::error(format!("invalid metric '{spec}': {e}")),
            }
        }
    }

    let group_by = args.get("group_by").and_then(|v| v.as_str());
    let include_archived = args
        .get("include_archived")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut wheres: Vec<crate::query::WhereClause> = Vec::new();
    if let Some(where_str) = args.get("where").and_then(|v| v.as_str()) {
        match parse_where_expr(where_str) {
            Ok(conds) => {
                for (field, op, value) in conds {
                    wheres.push(crate::query::WhereClause { field, op, value });
                }
            }
            Err(e) => return ToolCallResult::error(format!("invalid where: {e}")),
        }
    }

    let req = crate::ql::AggRequest {
        table,
        metrics: &metrics,
        group_by,
        where_clauses: &wheres,
        include_archived,
    };
    match crate::ql::aggregate(db, &req) {
        Ok(value) => ToolCallResult::json(&value),
        Err(e) => ToolCallResult::error(format!("aggregate failed: {e}")),
    }
}

/// Parse a JSON array of numbers into an `f32` vector.
fn parse_vector_arg(arr: &[Value]) -> Result<Vec<f32>, String> {
    arr.iter()
        .map(|v| v.as_f64().map(|f| f as f32).ok_or_else(|| "vector elements must be numbers".to_string()))
        .collect()
}

/// Render a scored record hit as JSON.
fn scored_to_json(record: &crate::Record, score: f32) -> Value {
    let mut json = record_to_json(record);
    json.as_object_mut()
        .unwrap()
        .insert("score".to_string(), json!(score));
    json
}

fn handle_add_vector(db: &Axil, args: &Value) -> ToolCallResult {
    let id_str = match args.get("id").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: id"),
    };
    let rid = match RecordId::from_string(id_str) {
        Ok(r) => r,
        Err(e) => return ToolCallResult::error(format!("invalid record ID: {e}")),
    };
    let vector = match args.get("vector").and_then(|v| v.as_array()) {
        Some(arr) => match parse_vector_arg(arr) {
            Ok(v) => v,
            Err(e) => return ToolCallResult::error(e),
        },
        None => return ToolCallResult::error("missing required parameter: vector (array of numbers)"),
    };
    let space = args.get("space").and_then(|v| v.as_str());
    let result = match space {
        Some(s) => db.add_vector_in(s, &rid, &vector),
        None => db.add_vector(&rid, &vector),
    };
    match result {
        Ok(()) => {
            let mut out = json!({
                "added": true,
                "id": id_str,
                "dimensions": vector.len(),
            });
            if let Some(s) = space {
                out.as_object_mut().unwrap().insert("space".to_string(), json!(s));
            }
            ToolCallResult::json(&out)
        }
        Err(e) => ToolCallResult::error(format!("add_vector failed: {e}")),
    }
}

fn handle_similar(db: &Axil, args: &Value) -> ToolCallResult {
    let space = args.get("space").and_then(|v| v.as_str());
    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
    let threshold = args.get("threshold").and_then(|v| v.as_f64()).map(|f| f as f32);

    // Resolve the query vector and the record (if any) to exclude.
    let (query, exclude): (Vec<f32>, Option<RecordId>) =
        if let Some(arr) = args.get("vector").and_then(|v| v.as_array()) {
            match parse_vector_arg(arr) {
                Ok(v) => (v, None),
                Err(e) => return ToolCallResult::error(e),
            }
        } else if let Some(id_str) = args.get("id").and_then(|v| v.as_str()) {
            let rid = match RecordId::from_string(id_str) {
                Ok(r) => r,
                Err(e) => return ToolCallResult::error(format!("invalid record ID: {e}")),
            };
            let stored = match space {
                Some(s) => db.get_vector_in(s, &rid),
                None => db.get_vector(&rid),
            };
            match stored {
                Ok(Some(v)) => (v, Some(rid)),
                Ok(None) => {
                    return ToolCallResult::error(format!(
                        "record {id_str} has no stored vector in this space"
                    ))
                }
                Err(e) => return ToolCallResult::error(format!("similar failed: {e}")),
            }
        } else {
            return ToolCallResult::error("provide either `vector` or `id`");
        };

    let fetch = if exclude.is_some() { top_k + 1 } else { top_k };
    let search = match space {
        Some(s) => db.similar_in(s, &query, fetch),
        None => db.similar_to_vector(&query, fetch),
    };
    match search {
        Ok(mut results) => {
            if let Some(ref ex) = exclude {
                results.retain(|(r, _)| &r.id != ex);
            }
            if let Some(t) = threshold {
                results.retain(|(_, score)| *score >= t);
            }
            results.truncate(top_k);
            let values: Vec<Value> =
                results.iter().map(|(r, s)| scored_to_json(r, *s)).collect();
            ToolCallResult::json(&json!(values))
        }
        Err(e) => ToolCallResult::error(format!("similar failed: {e}")),
    }
}

fn handle_lineage(db: &Axil, args: &Value) -> ToolCallResult {
    let id_str = match args.get("id").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: id"),
    };
    let rid = match RecordId::from_string(id_str) {
        Ok(r) => r,
        Err(e) => return ToolCallResult::error(format!("invalid record ID: {e}")),
    };
    let edge_type = args
        .get("edge_type")
        .and_then(|v| v.as_str())
        .unwrap_or(crate::util::edge_types::DERIVED_FROM);
    let direction = match args
        .get("direction")
        .and_then(|v| v.as_str())
        .map(crate::lineage::LineageDirection::parse)
    {
        None => crate::lineage::LineageDirection::Ancestors,
        Some(Ok(d)) => d,
        Some(Err(e)) => return ToolCallResult::error(e),
    };
    let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
    let fields: Option<Vec<String>> = args.get("fields").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect()
    });

    match crate::lineage::walk(db, &rid, edge_type, direction, max_depth, fields.as_deref()) {
        Ok(value) => ToolCallResult::json(&value),
        Err(e) => ToolCallResult::error(format!("lineage failed: {e}")),
    }
}

/// Parse a `--where`-style expression into one or more `(field, op, value)`
/// conditions, mirroring the CLI `parse_where_clause` grammar.
///
/// Each condition is read positionally as `field op value`: the field runs up
/// to whitespace or an operator character, the operator follows it (`>= <=
/// != == = > <` or the word operator `contains`), and the value is the rest.
/// Conditions join with `AND` (case-insensitive, whole word). Locating the
/// operator by position rather than by scanning the whole condition keeps
/// operator characters inside a value (`url contains ?q=1`) in the value.
///
/// A quote opens a quoted value only as the value's first character. Quoted
/// values are always strings and may hold `AND` or operator characters; a
/// quote anywhere else (`name = O'Brien`) is literal. Unquoted values run to
/// the next `AND` and are typed by `serde_json`, falling back to a bare
/// string.
///
/// Kept adapter-local (a small twin of the CLI helper) rather than shared
/// through the core, which is off-limits for this work.
fn parse_where_expr(input: &str) -> Result<Vec<(String, crate::Op, Value)>, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = skip_where_spaces(bytes, 0);
    while i < bytes.len() {
        // A stray `AND` (leading, trailing, or doubled) joins nothing.
        if matches_keyword(bytes, i, b"and") {
            i = skip_where_spaces(bytes, i + 3);
            continue;
        }
        let (cond, end) = parse_where_condition(input, i)?;
        out.push(cond);
        i = skip_where_spaces(bytes, end);
    }
    if out.is_empty() {
        return Err(format!("invalid where clause: {input}"));
    }
    Ok(out)
}

/// Symbol operators, longest spelling first so `>=` is never read as `>`.
const WHERE_SYMBOL_OPS: &[&str] = &[">=", "<=", "!=", "==", "=", ">", "<"];

/// Advance `i` past ASCII whitespace.
fn skip_where_spaces(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Parse the `field op value` condition starting at byte `start` of `input`,
/// returning it with the offset where it ends: the joining `AND`, or the end
/// of input.
///
/// Every offset this produces sits on an ASCII byte (whitespace, an operator,
/// a quote, `AND`) or the end of input, so slicing never splits a multi-byte
/// UTF-8 character.
fn parse_where_condition(
    input: &str,
    start: usize,
) -> Result<((String, crate::Op, Value), usize), String> {
    let bytes = input.as_bytes();
    let is_op_char = |b: u8| matches!(b, b'>' | b'<' | b'!' | b'=');
    let mut i = start;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !is_op_char(bytes[i]) {
        i += 1;
    }
    let field = input[start..i].to_string();
    if field.is_empty() {
        return Err(format!("field name must not be empty in '{input}'"));
    }

    i = skip_where_spaces(bytes, i);
    let rest = &input[i..];
    let op_str = if let Some(sym) = WHERE_SYMBOL_OPS.iter().find(|s| rest.starts_with(**s)) {
        *sym
    } else if matches_keyword(bytes, i, b"contains") {
        "contains"
    } else if rest.starts_with('!') {
        return Err(format!("'{input}': '!' must be part of the '!=' operator"));
    } else {
        return Err(format!(
            "invalid where clause: {input} (expected field=value, field>value, field contains value)"
        ));
    };
    let op: crate::Op = op_str.parse().map_err(|e| format!("{e}"))?;
    i = skip_where_spaces(bytes, i + op_str.len());

    if let Some(&q) = bytes.get(i).filter(|&&b| b == b'\'' || b == b'"') {
        let close = input[i + 1..]
            .find(q as char)
            .map(|p| i + 1 + p)
            .ok_or_else(|| {
                format!(
                    "invalid where clause: unterminated {} quote in '{input}'",
                    q as char
                )
            })?;
        let value = Value::String(input[i + 1..close].to_string());
        let end = skip_where_spaces(bytes, close + 1);
        if end < bytes.len() && !matches_keyword(bytes, end, b"and") {
            return Err(format!(
                "invalid where clause: unexpected text after the quoted value in '{input}'"
            ));
        }
        return Ok(((field, op, value), end));
    }

    let mut end = i;
    while end < bytes.len() && !matches_keyword(bytes, end, b"and") {
        end += 1;
    }
    let value = parse_where_value(input[i..end].trim())?;
    Ok(((field, op, value), end))
}

/// True when `kw` (ASCII, lowercase) occurs at `bytes[i..]` case-insensitively
/// as a whole word.
fn matches_keyword(bytes: &[u8], i: usize, kw: &[u8]) -> bool {
    let end = i + kw.len();
    if end > bytes.len() {
        return false;
    }
    if !bytes[i..end].iter().zip(kw).all(|(b, k)| b.eq_ignore_ascii_case(k)) {
        return false;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let before_ok = i == 0 || !is_ident(bytes[i - 1]);
    let after_ok = end >= bytes.len() || !is_ident(bytes[end]);
    before_ok && after_ok
}

/// Type a where-clause value: quoted → string; otherwise `serde_json` types it.
///
/// Backslash escapes are not interpreted inside quotes — a quote character of
/// the same kind cannot appear inside a quoted value (use the other quote
/// kind around it instead).
fn parse_where_value(val_str: &str) -> Result<Value, String> {
    let b = val_str.as_bytes();
    if val_str.len() >= 2
        && ((b[0] == b'\'' && b[val_str.len() - 1] == b'\'')
            || (b[0] == b'"' && b[val_str.len() - 1] == b'"'))
    {
        return Ok(Value::String(val_str[1..val_str.len() - 1].to_string()));
    }
    if let Ok(v) = serde_json::from_str(val_str) {
        return Ok(v);
    }
    // A leading number/bool/null followed by trailing text ("5 oops") is
    // almost certainly a typo'd expression (a missing AND) — error rather
    // than silently matching a garbage string literal. Plain multi-word
    // strings ("mean rev") still fall through to the bare-string case.
    if let Some(first) = val_str.split_whitespace().next() {
        if first.len() < val_str.trim().len()
            && serde_json::from_str::<Value>(first)
                .map(|v| !v.is_string())
                .unwrap_or(false)
        {
            return Err(format!(
                "ambiguous where value '{val_str}': quote it ('{val_str}') if you \
                 meant a string, or join conditions with AND if it is two conditions"
            ));
        }
    }
    Ok(Value::String(val_str.to_string()))
}

fn handle_delete(db: &Axil, args: &Value) -> ToolCallResult {
    let id_str = match args.get("id").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return ToolCallResult::error("missing required parameter: id"),
    };
    let id = match RecordId::from_string(id_str) {
        Ok(id) => id,
        Err(e) => return ToolCallResult::error(format!("invalid record ID: {e}")),
    };

    match db.delete(&id) {
        Ok(true) => ToolCallResult::json(&json!({"deleted": true, "id": id_str})),
        Ok(false) => ToolCallResult::error(format!("record not found: {id_str}")),
        Err(e) => ToolCallResult::error(format!("delete failed: {e}")),
    }
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn record_to_json(record: &crate::Record) -> Value {
    let mut json = json!({
        "id": record.id.to_string(),
        "table": record.table,
        "data": record.data,
        "created_at": record.created_at.to_rfc3339(),
        "updated_at": record.updated_at.to_rfc3339(),
    });
    if let Some(ref metadata) = record.metadata {
        json.as_object_mut()
            .unwrap()
            .insert("metadata".to_string(), metadata.clone());
    }
    json
}

/// Check if a record falls within the optional time range.
fn should_include_by_time(
    record: &crate::Record,
    after: Option<&str>,
    before: Option<&str>,
) -> bool {
    if let Some(after_str) = after {
        if let Ok(after_dt) = after_str.parse::<chrono::DateTime<chrono::Utc>>() {
            if record.created_at < after_dt {
                return false;
            }
        }
    }
    if let Some(before_str) = before {
        if let Ok(before_dt) = before_str.parse::<chrono::DateTime<chrono::Utc>>() {
            if record.created_at > before_dt {
                return false;
            }
        }
    }
    true
}

// ─── Intent-native write handlers (Track B) ────────────────────────────

fn handle_remember_decision(db: &Axil, args: &Value) -> ToolCallResult {
    let Some(summary) = args.get("summary").and_then(|v| v.as_str()) else {
        return ToolCallResult::error("missing required parameter: summary");
    };
    let reason = args.get("reason").and_then(|v| v.as_str());
    let files_vec = crate::util::extract_str_array(args, "files");
    let files: Vec<&str> = files_vec.iter().map(String::as_str).collect();
    let agent_id = args.get("agent_id").and_then(|v| v.as_str());
    let external_id = args.get("external_id").and_then(|v| v.as_str());
    let force_new = args
        .get("force_new")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match db.remember_decision(crate::DecisionInput {
        summary,
        reason,
        files: if files.is_empty() {
            None
        } else {
            Some(files.as_slice())
        },
        agent_id,
        external_id,
        force_new,
        source: crate::WriteSource::Mcp,
    }) {
        Ok(r) => ToolCallResult::json(&json!({
            "id": r.id.to_string(),
            "is_new": r.is_new,
            "superseded": r.superseded.iter().map(ToString::to_string).collect::<Vec<_>>(),
        })),
        Err(e) => ToolCallResult::error(format!("remember_decision failed: {e}")),
    }
}

fn handle_remember_error(db: &Axil, args: &Value) -> ToolCallResult {
    let Some(error) = args.get("error").and_then(|v| v.as_str()) else {
        return ToolCallResult::error("missing required parameter: error");
    };
    let root_cause = args.get("root_cause").and_then(|v| v.as_str());
    let fix = args.get("fix").and_then(|v| v.as_str());
    let files_vec = crate::util::extract_str_array(args, "files");
    let files: Vec<&str> = files_vec.iter().map(String::as_str).collect();
    let agent_id = args.get("agent_id").and_then(|v| v.as_str());
    let external_id = args.get("external_id").and_then(|v| v.as_str());
    let force_new = args
        .get("force_new")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match db.remember_error(crate::ErrorInput {
        error,
        root_cause,
        fix,
        files: if files.is_empty() {
            None
        } else {
            Some(files.as_slice())
        },
        agent_id,
        external_id,
        force_new,
        source: crate::WriteSource::Mcp,
    }) {
        Ok(r) => ToolCallResult::json(&json!({
            "id": r.id.to_string(),
            "is_new": r.is_new,
            "superseded": r.superseded.iter().map(ToString::to_string).collect::<Vec<_>>(),
        })),
        Err(e) => ToolCallResult::error(format!("remember_error failed: {e}")),
    }
}

fn handle_resolve_error(db: &Axil, args: &Value) -> ToolCallResult {
    let Some(error_id) = args.get("error_id").and_then(|v| v.as_str()) else {
        return ToolCallResult::error("missing required parameter: error_id");
    };
    let Ok(error_id) = RecordId::from_string(error_id) else {
        return ToolCallResult::error(format!("invalid record id: {error_id}"));
    };
    let by = match args.get("by").and_then(|v| v.as_str()) {
        Some(raw) => match RecordId::from_string(raw) {
            Ok(id) => Some(id),
            Err(_) => return ToolCallResult::error(format!("invalid record id: {raw}")),
        },
        None => None,
    };
    let reopen = args.get("reopen").and_then(|v| v.as_bool()).unwrap_or(false);
    match db.resolve_error(crate::ResolveInput {
        error_id: &error_id,
        by: by.as_ref(),
        note: args.get("note").and_then(|v| v.as_str()),
        reopen,
    }) {
        Ok(r) => ToolCallResult::json(&json!({
            "id": r.id.to_string(),
            "resolved": r.resolved,
            "resolved_by": r.resolved_by,
            "changed": r.changed,
        })),
        Err(e) => ToolCallResult::error(format!("resolve_error failed: {e}")),
    }
}

fn handle_set_preference(db: &Axil, args: &Value) -> ToolCallResult {
    let Some(key) = args.get("key").and_then(|v| v.as_str()) else {
        return ToolCallResult::error("missing required parameter: key");
    };
    let Some(value) = args.get("value") else {
        return ToolCallResult::error("missing required parameter: value");
    };
    match db.set_preference(key, value.clone()) {
        Ok(r) => ToolCallResult::json(&json!({
            "id": r.id.to_string(),
            "is_new": r.is_new,
            "key": key,
        })),
        Err(e) => ToolCallResult::error(format!("set_preference failed: {e}")),
    }
}

fn handle_close_session(db: &Axil, args: &Value) -> ToolCallResult {
    let Some(id) = args.get("id").and_then(|v| v.as_str()) else {
        return ToolCallResult::error("missing required parameter: id");
    };
    let summary = args.get("summary").and_then(|v| v.as_str());
    match db.close_session(id, summary) {
        Ok(r) => ToolCallResult::json(&json!({
            "id": r.id.to_string(),
            "session_id": id,
            "is_new": r.is_new,
        })),
        Err(e) => ToolCallResult::error(format!("close_session failed: {e}")),
    }
}

// ─── Boot handler (Track C) ────────────────────────────────────────────

fn handle_boot(db: &Axil, args: &Value) -> ToolCallResult {
    let token_budget = args
        .get("budget")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let topic = args.get("topic").and_then(|v| v.as_str()).map(String::from);
    let scope_vec = crate::util::extract_str_array(args, "scope");
    let scope = (!scope_vec.is_empty()).then_some(scope_vec);

    match db.boot(crate::BootOptions {
        token_budget,
        topic,
        scope,
    }) {
        Ok(ctx) => ToolCallResult::json(
            &serde_json::to_value(&ctx).expect("BootContext is always serializable"),
        ),
        Err(e) => ToolCallResult::error(format!("boot failed: {e}")),
    }
}

/// Read-only census of record types plus a light health verdict.
///
/// Answers "what kinds of memory does this brain hold, and is it healthy?"
/// without any shell access: per-table counts framed as the memory model
/// (not SQL columns), with every `_`-prefixed bookkeeping table rolled into a
/// single `_internal` bucket, and the overall `axil doctor` verdict reduced to
/// its read-only checks. Issues zero writes.
fn handle_inspect(db: &Axil, _args: &Value) -> ToolCallResult {
    let tables = match db.tables_with_counts() {
        Ok(t) => t,
        Err(e) => return ToolCallResult::error(format!("inspect failed: {e}")),
    };

    // Roll the user-facing tables out individually, collapsing every
    // `_`-prefixed bookkeeping table (entities, indexes, dep-docs, …) into one
    // opaque `_internal` bucket so the census reads as the memory model, not the
    // physical schema.
    let mut record_types = serde_json::Map::new();
    let mut internal_total: usize = 0;
    let mut total: usize = 0;
    for (name, count) in &tables {
        total += count;
        if name.starts_with('_') {
            internal_total += count;
        } else {
            record_types.insert(name.clone(), json!(count));
        }
    }
    if internal_total > 0 {
        record_types.insert("_internal".to_string(), json!(internal_total));
    }

    // `doctor()` is read-only (it only scans and counts); reuse its verdict and
    // per-check details for the light health summary.
    let health = match db.doctor() {
        Ok(report) => {
            let checks: Vec<Value> = report
                .checks
                .iter()
                .map(|c| {
                    json!({
                        "name": c.name,
                        "status": c.status,
                        "detail": c.detail,
                    })
                })
                .collect();
            json!({ "status": report.status, "checks": checks })
        }
        Err(e) => json!({ "status": "error", "detail": format!("doctor failed: {e}") }),
    };

    ToolCallResult::json(&json!({
        "record_types": record_types,
        "total_records": total,
        "health": health,
    }))
}

/// Pull-based "what changed since I last looked" over the durable semantic
/// event log. Returns committed facts only — never another agent's private
/// record body — so it surfaces cross-agent signals without relaxing session
/// isolation.
///
/// `next_cursor` is the resume point for the next pull: the last entry
/// *scanned*, not the last event returned, so events dropped by
/// `exclude_agent` are consumed once instead of rescanned forever. When
/// nothing new was scanned it echoes `since_cursor`, so a caught-up caller
/// never falls back to the start of the tape.
#[cfg(feature = "event-log")]
fn handle_recall_delta(db: &Axil, args: &Value) -> ToolCallResult {
    let since = args.get("since_cursor").and_then(|v| v.as_str());
    let exclude_agent = args.get("exclude_agent").and_then(|v| v.as_str());
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 1000) as usize;

    match db.recall_delta_page(since, exclude_agent, limit) {
        Ok(page) => {
            let next_cursor = page.next_cursor.or_else(|| since.map(str::to_string));
            let v = serde_json::to_value(&page.events).unwrap_or(json!([]));
            ToolCallResult::json(&json!({
                "events": v,
                "next_cursor": next_cursor,
                "count": page.events.len(),
            }))
        }
        Err(e) => ToolCallResult::error(format!("recall_delta failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Axil;
    use crate::indexer::{IndexConfig, ProjectIndexer};

    fn temp_db_with_index() -> (Axil, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.axil");
        let db = Axil::open(&path).build().unwrap();
        // Tiny fixture so the indexer creates code proxies.
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"f\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("lib.rs"),
            "//! Recall scoring entry.\npub fn recall() -> u32 { 0 }\npub fn vector_search() -> u32 { 0 }\n",
        )
        .unwrap();
        ProjectIndexer::new(&db, IndexConfig::default())
            .index_full(dir.path())
            .unwrap();
        (db, dir)
    }

    fn parse_json_payload(result: &ToolCallResult) -> Value {
        let block = &result.content[0];
        serde_json::from_str(&block.text).expect("MCP tool result text must be valid JSON")
    }

    #[test]
    fn resolve_error_tool_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("mcp.axil")).build().unwrap();
        let err = parse_json_payload(&dispatch(
            &db,
            "remember_error",
            &json!({"error": "release job fails with crates.io 403"}),
        ))["id"]
            .as_str()
            .unwrap()
            .to_string();
        let fix = parse_json_payload(&dispatch(
            &db,
            "remember_decision",
            &json!({"summary": "rotated the registry token"}),
        ))["id"]
            .as_str()
            .unwrap()
            .to_string();

        let resolved = dispatch(
            &db,
            "resolve_error",
            &json!({"error_id": err, "by": fix, "note": "token expired"}),
        );
        assert!(resolved.is_error.is_none(), "tool returned error");
        let body = parse_json_payload(&resolved);
        assert_eq!(body["resolved"], true);
        assert_eq!(body["changed"], true);
        assert_eq!(body["resolved_by"], fix);

        let reopened = parse_json_payload(&dispatch(
            &db,
            "resolve_error",
            &json!({"error_id": err, "reopen": true}),
        ));
        assert_eq!(reopened["resolved"], false);

        // A decision has no resolved/open lifecycle.
        let refused = dispatch(&db, "resolve_error", &json!({"error_id": fix}));
        assert_eq!(refused.is_error, Some(true));
        let missing = dispatch(&db, "resolve_error", &json!({}));
        assert_eq!(missing.is_error, Some(true));
    }

    #[test]
    fn code_search_tool_returns_proxy_pointers() {
        let (db, _dir) = temp_db_with_index();
        let result = dispatch(
            &db,
            "code_search",
            &json!({"query": "vector_search", "top_k": 5}),
        );
        assert!(result.is_error.is_none(), "tool returned error");
        let body = parse_json_payload(&result);
        let arr = body.as_array().expect("expected JSON array");
        assert!(
            arr.iter()
                .any(|r| r.get("symbol").and_then(Value::as_str) == Some("vector_search")),
            "expected vector_search in code_search results, got {body:?}"
        );
        // Every result is a proxy hit with required pointer fields.
        for r in arr {
            assert_eq!(r.get("source").and_then(Value::as_str), Some("proxy"));
            assert!(r.get("path").is_some());
            assert!(r.get("proxy_id").is_some());
        }
    }

    #[test]
    fn code_search_tool_validates_query() {
        let (db, _dir) = temp_db_with_index();
        let result = dispatch(&db, "code_search", &json!({}));
        assert_eq!(result.is_error, Some(true));
    }

    #[test]
    fn code_context_tool_returns_grouped_sections() {
        let (db, _dir) = temp_db_with_index();
        let result = dispatch(
            &db,
            "code_context",
            &json!({"task": "where does recall scoring live", "budget": 800}),
        );
        assert!(result.is_error.is_none());
        let body = parse_json_payload(&result);
        // The task_context returns an object with the documented keys.
        for key in [
            "task",
            "relevant_code",
            "related_memories",
            "relevant_modules",
        ] {
            assert!(
                body.get(key).is_some(),
                "missing {key} in code_context body"
            );
        }
        let relevant_code = body["relevant_code"]
            .as_array()
            .expect("relevant_code must be array");
        assert!(
            relevant_code.iter().any(
                |c| c.get("symbol").and_then(Value::as_str) == Some("recall")
                    || c.get("symbol").is_none()
            ),
            "relevant_code didn't surface a known proxy"
        );
    }

    #[test]
    fn code_context_rejects_invalid_budget() {
        let (db, _dir) = temp_db_with_index();
        // A present-but-invalid budget is a caller error, not a cue to
        // silently substitute the adaptive default.
        let neg = dispatch(&db, "code_context", &json!({"task": "x", "budget": -5}));
        assert_eq!(neg.is_error, Some(true), "negative budget must error");
        let frac = dispatch(&db, "code_context", &json!({"task": "x", "budget": 2.5}));
        assert_eq!(frac.is_error, Some(true), "fractional budget must error");
        // Omitted budget auto-sizes (no error).
        let auto = dispatch(&db, "code_context", &json!({"task": "x"}));
        assert!(auto.is_error.is_none(), "omitted budget should auto-size, not error");
    }

    #[test]
    fn code_context_tool_validates_task() {
        let (db, _dir) = temp_db_with_index();
        let result = dispatch(&db, "code_context", &json!({}));
        assert_eq!(result.is_error, Some(true));
    }

    #[test]
    fn tool_definitions_advertise_code_tools() {
        let names: Vec<String> = tool_definitions().into_iter().map(|d| d.name).collect();
        assert!(names.iter().any(|n| n == "code_search"));
        assert!(names.iter().any(|n| n == "code_context"));
    }

    #[test]
    fn inspect_tool_reports_census_and_health() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("inspect.axil")).build().unwrap();
        // Two user-facing tables plus whatever internal bookkeeping a bare
        // insert produces (`_`-prefixed rows must collapse, not leak).
        db.insert("decisions", json!({"summary": "chose redb"})).unwrap();
        db.insert("decisions", json!({"summary": "chose tantivy"})).unwrap();
        db.insert("errors", json!({"error": "lock contention"})).unwrap();

        let result = dispatch(&db, "inspect", &json!({}));
        assert!(result.is_error.is_none(), "inspect returned error: {result:?}");
        let body = parse_json_payload(&result);

        let record_types = body["record_types"]
            .as_object()
            .expect("record_types must be an object");
        assert_eq!(record_types["decisions"].as_u64(), Some(2));
        assert_eq!(record_types["errors"].as_u64(), Some(1));
        // No raw `_`-prefixed table name leaks; internal rows are bucketed.
        assert!(
            record_types.keys().all(|k| k == "_internal" || !k.starts_with('_')),
            "raw internal table leaked into census: {record_types:?}"
        );

        assert!(body["total_records"].as_u64().unwrap() >= 3);
        let status = body["health"]["status"]
            .as_str()
            .expect("health.status must be a string");
        assert!(
            matches!(status, "ok" | "warning" | "error"),
            "unexpected health status: {status}"
        );
        assert!(
            body["health"]["checks"].is_array(),
            "health.checks must be an array"
        );
    }

    #[test]
    fn inspect_tool_is_advertised() {
        let names: Vec<String> = tool_definitions().into_iter().map(|d| d.name).collect();
        assert!(names.iter().any(|n| n == "inspect"));
    }

    #[test]
    fn query_tool_is_advertised() {
        let names: Vec<String> = tool_definitions().into_iter().map(|d| d.name).collect();
        assert!(names.iter().any(|n| n == "query"));
    }

    #[test]
    fn query_tool_numeric_and_string_predicates() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("q.axil")).build().unwrap();
        db.insert(
            "autopsies",
            json!({"family":"meanrev","oos_sharpe":0.5,"trades":5}),
        )
        .unwrap();
        db.insert(
            "autopsies",
            json!({"family":"meanrev","oos_sharpe":0.1,"trades":100}),
        )
        .unwrap();
        db.insert(
            "autopsies",
            json!({"family":"momentum","oos_sharpe":0.9,"trades":20}),
        )
        .unwrap();

        // One --where string, AND across a numeric and a quoted-string predicate.
        let result = dispatch(
            &db,
            "query",
            &json!({
                "table": "autopsies",
                "where": "oos_sharpe > 0.3 AND family = 'meanrev'"
            }),
        );
        assert!(result.is_error.is_none(), "query errored: {result:?}");
        let body = parse_json_payload(&result);
        let arr = body.as_array().expect("expected JSON array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["data"]["family"], "meanrev");
        assert_eq!(arr[0]["data"]["trades"], 5);
    }

    #[test]
    fn query_tool_numeric_comparison_not_lexicographic() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("q2.axil")).build().unwrap();
        db.insert("autopsies", json!({"trades":5})).unwrap();
        db.insert("autopsies", json!({"trades":100})).unwrap();

        let result = dispatch(
            &db,
            "query",
            &json!({"table":"autopsies","where":"trades < 30"}),
        );
        let body = parse_json_payload(&result);
        let arr = body.as_array().expect("expected JSON array");
        assert_eq!(arr.len(), 1, "trades<30 must match 5 numerically, not 100");
        assert_eq!(arr[0]["data"]["trades"], 5);
    }

    #[test]
    fn query_tool_invalid_where_errors() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("q3.axil")).build().unwrap();
        let result = dispatch(&db, "query", &json!({"table":"t","where":"nonsense"}));
        assert_eq!(result.is_error, Some(true));
    }

    #[test]
    fn where_expr_trailing_garbage_after_scalar_errors() {
        // Twin of the CLI parser's guard: "5 oops" errors, bare words pass.
        assert!(parse_where_expr("trades = 5 oops").is_err());
        assert_eq!(
            parse_where_expr("family = mean rev").unwrap()[0].2,
            json!("mean rev")
        );
    }

    #[test]
    fn query_tool_unterminated_quote_errors() {
        // A dangling quote must error, not silently match nothing.
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("q4.axil")).build().unwrap();
        let result = dispatch(&db, "query", &json!({"table":"t","where":"family = 'meanrev"}));
        assert_eq!(result.is_error, Some(true));
        assert!(parse_where_expr("family = 'meanrev").is_err());
        assert!(parse_where_expr("family = 'meanrev'").is_ok());
    }

    /// Where-clause cases shared verbatim with the CLI twin's
    /// `where_clause_cases` so the two parsers can't drift apart. `Ok` lists
    /// each condition as `(field, op as Debug, value)`; `Err` holds a substring
    /// of the error.
    #[allow(clippy::type_complexity)]
    fn where_clause_cases() -> Vec<(&'static str, Result<Vec<(&'static str, &'static str, Value)>, &'static str>)> {
        vec![
            ("score>80", Ok(vec![("score", "Gt", json!(80))])),
            (
                "oos_sharpe > 0.3 AND family = 'meanrev'",
                Ok(vec![("oos_sharpe", "Gt", json!(0.3)), ("family", "Eq", json!("meanrev"))]),
            ),
            (
                "a>1 and b<2 And c=3",
                Ok(vec![("a", "Gt", json!(1)), ("b", "Lt", json!(2)), ("c", "Eq", json!(3))]),
            ),
            (
                "x>=1 AND y<=2 AND z != 'bull' AND w == 4",
                Ok(vec![
                    ("x", "Gte", json!(1)),
                    ("y", "Lte", json!(2)),
                    ("z", "Ne", json!("bull")),
                    ("w", "Eq", json!(4)),
                ]),
            ),
            ("note = 'buy AND hold >= now'", Ok(vec![("note", "Eq", json!("buy AND hold >= now"))])),
            (r#"family = "mean rev""#, Ok(vec![("family", "Eq", json!("mean rev"))])),
            (r#"q = "it's""#, Ok(vec![("q", "Eq", json!("it's"))])),
            ("regime = '5'", Ok(vec![("regime", "Eq", json!("5"))])),
            ("family = mean rev", Ok(vec![("family", "Eq", json!("mean rev"))])),
            ("summary contains 'timeout'", Ok(vec![("summary", "Contains", json!("timeout"))])),
            ("name=O'Brien", Ok(vec![("name", "Eq", json!("O'Brien"))])),
            (
                "name = O'Brien AND n = 1",
                Ok(vec![("name", "Eq", json!("O'Brien")), ("n", "Eq", json!(1))]),
            ),
            ("url contains ?q=1", Ok(vec![("url", "Contains", json!("?q=1"))])),
            (
                "url CONTAINS 'a=b' and n>1",
                Ok(vec![("url", "Contains", json!("a=b")), ("n", "Gt", json!(1))]),
            ),
            ("contains_count > 3", Ok(vec![("contains_count", "Gt", json!(3))])),
            ("=5", Err("field name must not be empty")),
            ("just_a_field", Err("expected field=value")),
            ("x ! 5", Err("'!' must be part of the '!=' operator")),
            ("trades = 5 oops", Err("ambiguous where value")),
            ("family = 'meanrev", Err("unterminated ' quote")),
            ("a = \"x AND b = 2", Err("unterminated \" quote")),
            ("note = 'a' b", Err("unexpected text after the quoted value")),
        ]
    }

    #[test]
    fn where_clause_table() {
        for (input, expected) in where_clause_cases() {
            let got = parse_where_expr(input);
            match expected {
                Ok(want) => {
                    let got: Vec<(String, String, Value)> = got
                        .unwrap_or_else(|e| panic!("{input:?} should parse: {e}"))
                        .into_iter()
                        .map(|(field, op, value)| (field, format!("{op:?}"), value))
                        .collect();
                    let want: Vec<(String, String, Value)> = want
                        .into_iter()
                        .map(|(field, op, value)| (field.to_string(), op.to_string(), value))
                        .collect();
                    assert_eq!(got, want, "{input:?}");
                }
                Err(needle) => {
                    let err = match got {
                        Ok(conds) => panic!("{input:?} should fail, parsed {conds:?}"),
                        Err(e) => e.to_string(),
                    };
                    assert!(err.contains(needle), "{input:?}: {err:?} lacks {needle:?}");
                }
            }
        }
    }

    #[test]
    fn query_tool_where_value_keeps_apostrophes_and_operator_chars() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("q5.axil")).build().unwrap();
        db.insert("people", json!({"name": "O'Brien", "url": "https://x/?q=1"}))
            .unwrap();
        db.insert("people", json!({"name": "Smith", "url": "https://y/"}))
            .unwrap();
        for clause in ["name=O'Brien", "url contains ?q=1"] {
            let result = dispatch(&db, "query", &json!({"table": "people", "where": clause}));
            assert!(result.is_error.is_none(), "{clause}: {result:?}");
            let body = parse_json_payload(&result);
            let rows = body.as_array().expect("expected JSON array");
            assert_eq!(rows.len(), 1, "{clause} must match exactly O'Brien");
            assert_eq!(rows[0]["data"]["name"], "O'Brien");
        }
    }

    #[test]
    fn read_only_classification() {
        assert!(is_read_only_call("recall", &json!({"query": "q"})));
        assert!(is_read_only_call("get", &json!({"id": "x"})));
        // A cross-project fan-out opens sibling databases for writing.
        assert!(!is_read_only_call("recall", &json!({"query": "q", "across": ["a"]})));
        assert!(is_read_only_call("recall", &json!({"query": "q", "across": []})));
        for write in ["store", "link", "delete", "add_vector", "checkpoint", "cache_get"] {
            assert!(!is_read_only_call(write, &json!({})), "{write} must serialize");
        }
        // Unknown (e.g. plugin) tools are serialized by default.
        assert!(!is_read_only_call("some_plugin_tool", &json!({})));
    }

    /// Drift guard: every read-only entry names a tool this build can expose,
    /// so a rename can't leave a stale entry for a future tool to inherit.
    #[test]
    fn read_only_tools_name_real_tools() {
        let mut names: std::collections::HashSet<String> =
            tool_definitions().into_iter().map(|t| t.name).collect();
        for surface in crate::bundle::builtin_mcp_surfaces(&crate::AxilConfig::default()) {
            names.extend(surface.tools.into_iter().map(|t| t.name));
        }
        for name in READ_ONLY_TOOLS {
            let feature_gated = (*name == "recall_delta" && !cfg!(feature = "event-log"))
                || (*name == "checkpoint_show" && !cfg!(feature = "checkpoint"))
                || (*name == "aggregate" && !cfg!(feature = "ql"));
            assert!(
                feature_gated || names.contains(*name),
                "READ_ONLY_TOOLS lists `{name}`, which is not an MCP tool"
            );
        }
    }

    #[cfg(feature = "ql")]
    #[test]
    fn aggregate_tool_is_advertised() {
        let names: Vec<String> = tool_definitions().into_iter().map(|d| d.name).collect();
        assert!(names.iter().any(|n| n == "aggregate"));
    }

    #[cfg(feature = "ql")]
    #[test]
    fn aggregate_tool_histogram_and_avg() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("agg.axil")).build().unwrap();
        db.insert("autopsies", json!({"kill_reason":"drawdown","decay":2.0}))
            .unwrap();
        db.insert("autopsies", json!({"kill_reason":"drawdown","decay":4.0}))
            .unwrap();
        db.insert("autopsies", json!({"kill_reason":"fees","decay":9.0}))
            .unwrap();

        let result = dispatch(
            &db,
            "aggregate",
            &json!({
                "table": "autopsies",
                "metrics": ["count", "avg(decay)"],
                "group_by": "kill_reason"
            }),
        );
        assert!(result.is_error.is_none(), "aggregate errored: {result:?}");
        let body = parse_json_payload(&result);
        assert_eq!(body["total_rows"], 3);
        let groups = body["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["group"], "drawdown");
        assert_eq!(groups[0]["count"], 2);
        assert_eq!(groups[0]["avg_decay"], 3.0);
        assert_eq!(groups[1]["group"], "fees");
        assert_eq!(groups[1]["count"], 1);
    }

    #[cfg(feature = "ql")]
    #[test]
    fn aggregate_tool_invalid_metric_errors() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("agg2.axil")).build().unwrap();
        let result = dispatch(
            &db,
            "aggregate",
            &json!({"table":"t","metrics":["median(x)"]}),
        );
        assert_eq!(result.is_error, Some(true));
    }

    #[cfg(feature = "event-log")]
    #[test]
    fn recall_delta_tool_is_advertised_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("delta.axil")).build().unwrap();
        db.set_event_log_enabled(true);

        // The tool is in the advertised surface when the feature is on.
        let names: Vec<String> = tool_definitions().into_iter().map(|d| d.name).collect();
        assert!(names.iter().any(|n| n == "recall_delta"));

        // Two allowlisted events by different agents.
        db.insert(
            "errors",
            json!({"error": "a", "fix": "f", "_agent_id": "agent-a"}),
        )
        .unwrap();
        db.insert(
            "errors",
            json!({"error": "b", "fix": "f", "_agent_id": "agent-b"}),
        )
        .unwrap();

        // Full pull returns both events plus a resumable cursor.
        let all = dispatch(&db, "recall_delta", &json!({}));
        assert!(all.is_error.is_none(), "recall_delta errored: {all:?}");
        let body = parse_json_payload(&all);
        assert_eq!(body["count"].as_u64(), Some(2));
        assert!(body["next_cursor"].is_string());

        // exclude_agent drops that agent's event.
        let filtered = dispatch(&db, "recall_delta", &json!({"exclude_agent": "agent-a"}));
        let body = parse_json_payload(&filtered);
        assert_eq!(body["count"].as_u64(), Some(1));
        assert_eq!(
            body["events"][0]["agent_id"].as_str(),
            Some("agent-b"),
            "exclude_agent must drop agent-a's event"
        );
    }

    #[test]
    fn vector_and_lineage_tools_advertised() {
        let names: Vec<String> = tool_definitions().into_iter().map(|d| d.name).collect();
        assert!(names.iter().any(|n| n == "add_vector"));
        assert!(names.iter().any(|n| n == "similar"));
        assert!(names.iter().any(|n| n == "lineage"));
    }

    #[cfg(feature = "vector")]
    #[test]
    fn add_vector_and_similar_tools_default_space() {
        use crate::vector::AxilBuilderVectorExt;
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("vec.axil"))
            .with_vector(3)
            .unwrap();
        let db = crate::vector::with_vector_spaces(db).build().unwrap();
        let a = db.insert("v", json!({"n": "a"})).unwrap();
        let b = db.insert("v", json!({"n": "b"})).unwrap();

        let r = dispatch(&db, "add_vector", &json!({"id": a.id.to_string(), "vector": [1.0, 0.0, 0.0]}));
        assert!(r.is_error.is_none(), "add_vector errored: {r:?}");
        assert_eq!(parse_json_payload(&r)["dimensions"], 3);
        dispatch(&db, "add_vector", &json!({"id": b.id.to_string(), "vector": [0.9, 0.1, 0.0]}));

        let s = dispatch(&db, "similar", &json!({"vector": [1.0, 0.0, 0.0], "top_k": 2}));
        assert!(s.is_error.is_none(), "similar errored: {s:?}");
        let arr = parse_json_payload(&s).as_array().unwrap().to_vec();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["id"].as_str().unwrap(), a.id.to_string());
        assert!(arr[0]["score"].as_f64().unwrap() > 0.99);
    }

    #[cfg(feature = "vector")]
    #[test]
    fn similar_tool_id_threshold_named_space() {
        use crate::vector::AxilBuilderVectorExt;
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("fp.axil"))
            .with_vector(3)
            .unwrap();
        let db = crate::vector::with_vector_spaces(db).build().unwrap();
        let a = db.insert("fp", json!({"n": "a"})).unwrap();
        let b = db.insert("fp", json!({"n": "b"})).unwrap();
        let c = db.insert("fp", json!({"n": "c"})).unwrap();
        // 3-dim fp space: a & b near-duplicate (cos ≈ 0.97), c orthogonal.
        dispatch(&db, "add_vector", &json!({"id": a.id.to_string(), "vector": [1.0, 0.0, 0.0], "space": "fp"}));
        dispatch(&db, "add_vector", &json!({"id": b.id.to_string(), "vector": [1.0, 0.25, 0.0], "space": "fp"}));
        dispatch(&db, "add_vector", &json!({"id": c.id.to_string(), "vector": [0.0, 0.0, 1.0], "space": "fp"}));

        let s = dispatch(
            &db,
            "similar",
            &json!({"id": a.id.to_string(), "threshold": 0.9, "space": "fp"}),
        );
        assert!(s.is_error.is_none(), "similar errored: {s:?}");
        let arr = parse_json_payload(&s).as_array().unwrap().to_vec();
        assert_eq!(arr.len(), 1, "threshold 0.9 returns only the twin");
        assert_eq!(arr[0]["id"].as_str().unwrap(), b.id.to_string());
    }

    #[cfg(feature = "graph")]
    #[test]
    fn lineage_tool_walks_chain_with_deltas() {
        use crate::graph::AxilBuilderGraphExt;
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("lin.axil"))
            .with_graph_engine()
            .unwrap()
            .build()
            .unwrap();
        let a = db.insert("trials", json!({"n": "A", "sharpe": 1.0})).unwrap();
        let b = db.insert("trials", json!({"n": "B", "sharpe": 1.5})).unwrap();
        db.relate(&a.id, "derived_from", &b.id, Some(json!({"mutation": "m1"})))
            .unwrap();

        let r = dispatch(&db, "lineage", &json!({"id": a.id.to_string(), "fields": ["sharpe"]}));
        assert!(r.is_error.is_none(), "lineage errored: {r:?}");
        let body = parse_json_payload(&r);
        let hops = body["hops"].as_array().unwrap();
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0]["id"].as_str().unwrap(), a.id.to_string());
        assert_eq!(hops[1]["id"].as_str().unwrap(), b.id.to_string());
        assert!((hops[1]["delta"]["sharpe"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    }
}
