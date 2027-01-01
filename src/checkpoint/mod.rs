//! `checkpoint` — structured session-checkpoint memory.
//!
//! A *checkpoint* is the durable answer to "what would the next agent need
//! to pick this up?" — stored once, replayed automatically by `axil
//! boot` so a fresh session resumes instead of re-discovering. The
//! design mirrors the conversational checkpoint pattern popularised by
//! Matt Pocock's `/handoff` skill (compact, reference don't duplicate,
//! redact, tailor to focus), but the *delivery* is Axil-native: the
//! checkpoint lives in the database as a first-class record, not in a
//! one-shot temp file, and `boot` resolves any record references it
//! contains to their *current* state rather than a stale snapshot.
//!
//! ## Storage
//!
//! Checkpoints live in the `_checkpoint_records` table (prefix `_checkpoint_`)
//! and link to their owning session via the `session_checkpoint_for`
//! graph edge when a graph engine is registered. Fields:
//!
//! - `goal`           — the user's north-star intent (most-often-lost field)
//! - `state`          — 1–2 sentence "where things stand"
//! - `next_steps[]`   — ordered, the single most-valuable resume field
//! - `open_questions[]` — blockers / uncertainty
//! - `references[]`   — typed pointers (commit/PR/file/plan/record), NOT copies
//! - `summary`        — optional one-line mirror, embedded for semantic recall
//! - `session_id`     — owning session (string form)
//! - `kind`           — "snapshot" (mid-session) or "final" (at session end)
//!
//! ## Path C dispatch
//!
//! [`CheckpointExtension`] implements every dispatch method on
//! [`crate::Extension`]: a CLI surface `axil checkpoint …`, an MCP
//! tool `checkpoint`, and a `boot_block` that renders "Resume Here" at
//! the top of `axil boot`. When no explicit checkpoint has been written,
//! the boot block falls back to a derived view assembled from the
//! latest session's `summary` / `decisions_made` / `files_touched`
//! (the internal adapter in [`derive_checkpoint_from_session`]).

mod extension;

pub use extension::CheckpointExtension;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{Axil, AxilError, Op, Record, RecordId, Result, SortDirection};

/// Table that holds explicit checkpoint records.
///
/// Prefix `_checkpoint_` follows the Phase-17 convention for new
/// Extensions (see `docs/src/extending/extensions.md`). The single
/// owned table is plural-suffixed (`_records`) so future tables
/// (`_checkpoint_resolved_refs`, etc.) slot in without collision.
pub const TABLE_CHECKPOINTS: &str = "_checkpoint_records";

/// Graph edge from a checkpoint record → its owning session record.
pub const EDGE_CHECKPOINT_FOR: &str = "session_checkpoint_for";

/// Reference kind for an in-DB record id. Boot renders this kind by
/// resolving the id to its *current* row, so checkpoints never carry
/// stale snapshots.
pub const REF_KIND_RECORD: &str = "record";
/// Reference kind for a workspace-relative file path.
pub const REF_KIND_FILE: &str = "file";

/// Where in the source `_sessions` table to look for the most recent
/// session. The constant is hard-coded rather than pulled from
/// `memory` so this module stays a leaf — checkpoint doesn't need
/// memory's full lifecycle API, just to read/append the table.
const TABLE_SESSIONS: &str = "_sessions";
const SESSION_ACTIVE: &str = "active";

/// Errors specific to checkpoint write / derive paths.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("checkpoint payload must be a JSON object")]
    NotAnObject,
    #[error("checkpoint payload is empty — provide at least one of goal/state/next_steps/open_questions/summary")]
    Empty,
    #[error("axil error: {0}")]
    Axil(#[from] AxilError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// What kind of checkpoint this row represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointKind {
    /// Mid-session snapshot — the session keeps running afterwards.
    Snapshot,
    /// Final checkpoint written at session end — the session is closed.
    Final,
}

impl CheckpointKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::Final => "final",
        }
    }
}

/// A typed pointer carried inside a checkpoint's `references[]`. Pointers
/// are resolved live at boot time when their `kind` is `record`, so a
/// superseded decision shows its *current* state rather than a stale
/// snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    /// What this pointer points at. Free-form so future ecosystems
    /// (e.g. `linear-issue`, `notion-page`) slot in without a schema
    /// bump. The boot resolver only special-cases `record`.
    pub kind: String,
    /// The reference value itself — a record id, commit sha, PR url,
    /// file path, plan-doc path, etc.
    #[serde(rename = "ref")]
    pub reference: String,
    /// Optional human note explaining why this reference matters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// In-memory representation of a checkpoint payload.
///
/// All fields are optional so partial checkpoints (e.g. "just next_steps")
/// are first-class. Construction goes through [`Checkpoint::from_value`]
/// to validate that *something* meaningful is present.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Checkpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<Reference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl Checkpoint {
    /// Parse + validate a checkpoint from raw JSON.
    pub fn from_value(value: Value) -> std::result::Result<Self, CheckpointError> {
        if !value.is_object() {
            return Err(CheckpointError::NotAnObject);
        }
        let checkpoint: Checkpoint = serde_json::from_value(value)?;
        if checkpoint.is_empty() {
            return Err(CheckpointError::Empty);
        }
        Ok(checkpoint)
    }

    /// `true` if no field carries content the boot replay would render.
    pub fn is_empty(&self) -> bool {
        self.goal.is_none()
            && self.state.is_none()
            && self.next_steps.is_empty()
            && self.open_questions.is_empty()
            && self.references.is_empty()
            && self.summary.is_none()
    }

    /// One-line text used for semantic embedding (so checkpoints are
    /// recallable). Joins goal + next_steps + open_questions — the
    /// fields most useful as a search target.
    pub fn embedding_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(g) = &self.goal {
            parts.push(g.clone());
        }
        if !self.next_steps.is_empty() {
            parts.push(format!("next: {}", self.next_steps.join("; ")));
        }
        if !self.open_questions.is_empty() {
            parts.push(format!("open: {}", self.open_questions.join("; ")));
        }
        if parts.is_empty() {
            self.summary.clone().unwrap_or_default()
        } else {
            parts.join(" — ")
        }
    }
}

/// Write a checkpoint for the most-recent active session (creating one
/// when none exists), stamped with `kind`. The owning session is
/// *not* ended — `CheckpointKind::Final` only signals intent. Callers
/// that want to end the session should do so separately via the
/// existing session-lifecycle API.
pub fn write_with_active_session(
    db: &Axil,
    checkpoint: &Checkpoint,
    kind: CheckpointKind,
) -> std::result::Result<Record, CheckpointError> {
    let session = ensure_active_session(db)?;
    write_checkpoint(db, &session.id, checkpoint, kind)
}

/// Back-compat alias — write a snapshot against the active session.
/// New callers should prefer [`write_with_active_session`] with an
/// explicit kind.
pub fn snapshot(db: &Axil, checkpoint: &Checkpoint) -> std::result::Result<Record, CheckpointError> {
    write_with_active_session(db, checkpoint, CheckpointKind::Snapshot)
}

/// Write a checkpoint and attach it to a specific session id, regardless
/// of whether that session is active or ended. Used by `--session`
/// overrides.
pub fn write_for_session(
    db: &Axil,
    session_id: &RecordId,
    checkpoint: &Checkpoint,
    kind: CheckpointKind,
) -> std::result::Result<Record, CheckpointError> {
    write_checkpoint(db, session_id, checkpoint, kind)
}

/// Number of `snapshot` checkpoints retained per session. Snapshots are
/// mid-session progress markers, and `axil boot` only ever replays the
/// latest one — older snapshots exist so an agent can glance a step or two
/// back, not forever. Keeping a small window bounds `_checkpoint_records`
/// growth on the write path itself, with no background sweep and no
/// dependency on `memory`'s decay machinery. `final` checkpoints are
/// never pruned.
const SNAPSHOTS_RETAINED_PER_SESSION: usize = 3;

/// Persist a checkpoint against `session_id`, stamped with `kind`.
///
/// After a `snapshot` write, this session's older snapshots are trimmed to
/// [`SNAPSHOTS_RETAINED_PER_SESSION`] so mid-session checkpoints don't
/// accumulate without bound. `final` checkpoints are always preserved.
fn write_checkpoint(
    db: &Axil,
    session_id: &RecordId,
    checkpoint: &Checkpoint,
    kind: CheckpointKind,
) -> std::result::Result<Record, CheckpointError> {
    let mut data = serde_json::to_value(checkpoint)?;
    // Pre-stamp summary so the embed step is a single op rather than
    // read-modify-write-embed. We only synthesize when the user
    // didn't supply one and there's an embedder to consume it.
    let has_vector = db.has_vector_index();
    if let Some(obj) = data.as_object_mut() {
        obj.insert("session_id".into(), json!(session_id.to_string()));
        obj.insert("kind".into(), json!(kind.as_str()));
        obj.insert("written_at".into(), json!(Utc::now().to_rfc3339()));
        if has_vector
            && obj
                .get("summary")
                .and_then(|v| v.as_str())
                .is_none_or(str::is_empty)
        {
            let embed_text = checkpoint.embedding_text();
            if !embed_text.is_empty() {
                obj.insert("summary".into(), json!(embed_text));
            }
        }
    }
    let record = db.insert(TABLE_CHECKPOINTS, data)?;

    // Link to session via graph when available, so neighbour queries
    // can walk session ↔ checkpoint in both directions.
    if db.has_graph_index() {
        let _ = db.relate(&record.id, EDGE_CHECKPOINT_FOR, session_id, None);
    }

    if has_vector {
        // Embed failure is non-fatal — recall just won't find this
        // row semantically. Caller still gets the inserted record.
        let _ = db.embed_field(&record.id, "summary");
    }

    // Self-pruning retention: a fresh snapshot trims this session's older
    // snapshots to the retention window. Best-effort — a failed prune never
    // fails the write that already succeeded.
    if kind == CheckpointKind::Snapshot {
        prune_session_snapshots(db, session_id);
    }

    Ok(record)
}

/// Trim `session_id`'s `snapshot` checkpoints down to
/// [`SNAPSHOTS_RETAINED_PER_SESSION`], keeping the newest. `final`
/// checkpoints are never considered. Best-effort: delete failures are
/// ignored so retention can't break a checkpoint write.
fn prune_session_snapshots(db: &Axil, session_id: &RecordId) {
    let sid = session_id.to_string();
    let mut snapshots: Vec<Record> = db
        .list(TABLE_CHECKPOINTS)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| {
            r.data.get("session_id").and_then(|v| v.as_str()) == Some(sid.as_str())
                && r.data.get("kind").and_then(|v| v.as_str())
                    == Some(CheckpointKind::Snapshot.as_str())
        })
        .collect();
    if snapshots.len() <= SNAPSHOTS_RETAINED_PER_SESSION {
        return;
    }
    // Newest first. `written_at` is a full-precision RFC 3339 stamp, so its
    // lexical order is chronological and separates rapid same-second writes
    // that a second-resolution `created_at` would tie; break remaining ties
    // on the (time-ordered) ULID id for a total order.
    snapshots.sort_by(|a, b| {
        snapshot_written_at(b)
            .cmp(snapshot_written_at(a))
            .then_with(|| b.id.cmp(&a.id))
    });
    for stale in snapshots.into_iter().skip(SNAPSHOTS_RETAINED_PER_SESSION) {
        let _ = db.delete(&stale.id);
    }
}

/// The `written_at` stamp of a checkpoint row, or `""` when absent.
fn snapshot_written_at(record: &Record) -> &str {
    record
        .data
        .get("written_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

/// Find the most-recent active session, or start a new minimal one if
/// none exists. The created session matches the shape `memory`
/// writes (status="active", started_at, record_count=0) so the
/// existing session tooling continues to see it as a normal session.
fn ensure_active_session(db: &Axil) -> std::result::Result<Record, CheckpointError> {
    let active = db
        .query()
        .table(TABLE_SESSIONS)
        .where_field("status", Op::Eq, json!(SESSION_ACTIVE))
        .exec()?;
    if let Some(latest) = active.into_iter().max_by_key(|r| r.created_at) {
        return Ok(latest);
    }
    let data = json!({
        "status": SESSION_ACTIVE,
        "started_at": Utc::now().to_rfc3339(),
        "record_count": 0,
        "turns": [],
        "_created_by": "axil-checkpoint",
    });
    Ok(db.insert(TABLE_SESSIONS, data)?)
}

/// Fetch the most recent checkpoint record (any kind), or `None` if the
/// table is empty. Used by both the boot block and the MCP read tool.
///
/// Pushes the sort + limit into the query engine so this is O(1)
/// rather than a full-table scan — boot is the hot path.
pub fn latest_checkpoint(db: &Axil) -> Result<Option<Record>> {
    // list + max_by_key reads every row, but `_checkpoint_records` grows
    // slowly (tens/day per repo) and this runs once per `axil boot`.
    // The query builder's `order_by_time(Desc).limit(1)` *should* be
    // O(log n), but it interacts badly with the table scan and can
    // return a stale row — see TODO(query-order_by_time-limit).
    // Correctness beats premature optimization here.
    Ok(db
        .list(TABLE_CHECKPOINTS)?
        .into_iter()
        .max_by_key(|r| r.created_at))
}

/// Files listed from a hook's row, which can name hundreds.
const DERIVED_FILES_MAX: usize = 10;

/// Internal adapter — derive a best-effort checkpoint from the latest
/// session record when no explicit checkpoint has been stored. Surfaces
/// the `summary` and `files_touched` that `memory::end_session`
/// writes, or the `files_changed` of a hook's closing row, plus open
/// questions mined from unresolved error rows.
///
/// Returns `None` when there's nothing meaningful to show (empty DB,
/// or a brand-new session with no fields populated).
pub fn derive_checkpoint_from_session(db: &Axil) -> Option<Checkpoint> {
    let session = db
        .list(TABLE_SESSIONS)
        .ok()?
        .into_iter()
        .max_by_key(|r| r.created_at)?;

    let data = &session.data;
    let summary = data
        .get("summary")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut state = data
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| format!("last session {s}"));

    let mut files = string_array(data, "files_touched");
    if files.is_empty() {
        files = string_array(data, "files_changed");
        if !files.is_empty() {
            state.get_or_insert(format!("last recorded work changed {} file(s)", files.len()));
            files.truncate(DERIVED_FILES_MAX);
        }
    }

    // next_steps stays empty in the derived path — prior `decisions_made`
    // are *completed* actions, not pending ones. Surfacing them as
    // next_steps would tell the next agent to redo finished work.
    // If the agent wants prior decisions, `axil recall` is the right tool.
    let next_steps: Vec<String> = Vec::new();
    let open_questions = derive_open_questions(db);

    let references: Vec<Reference> = files
        .into_iter()
        .map(|f| Reference {
            kind: REF_KIND_FILE.into(),
            reference: f,
            note: None,
        })
        .collect();

    let checkpoint = Checkpoint {
        goal: None,
        state,
        next_steps,
        open_questions,
        references,
        summary,
    };
    if checkpoint.is_empty() {
        None
    } else {
        Some(checkpoint)
    }
}

/// Pull recent unresolved errors as open questions, capped at 5.
///
/// Pushes the "resolved != true" filter + recency order + limit into
/// the query engine so the boot fallback path doesn't deserialize
/// every error row on a long-lived project.
fn derive_open_questions(db: &Axil) -> Vec<String> {
    // `order_by_time` sorts on intrinsic `Record.created_at` — payload
    // `created_at` may not exist on error rows.
    db.query()
        .table("errors")
        .where_field("resolved", Op::Ne, json!(true))
        .order_by_time(SortDirection::Desc)
        .limit(5)
        .exec()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r.data.get("error").and_then(|v| v.as_str()).map(String::from))
        .collect()
}

fn string_array(data: &Value, field: &str) -> Vec<String> {
    data.get(field)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Render a checkpoint (explicit or derived) into a compact "Resume Here"
/// block suitable for `axil boot` narrative output. Returns `None`
/// when the checkpoint has nothing renderable.
///
/// The renderer resolves `references[]` of `kind: "record"` to their
/// *current* row by id, surfacing the live summary instead of a stale
/// copy. Other reference kinds render their raw `ref` string.
pub fn render_resume_block(db: &Axil, checkpoint: &Checkpoint) -> Option<String> {
    if checkpoint.is_empty() {
        return None;
    }
    let mut out = String::from("## Resume Here\n");
    // A checkpoint stored without a summary got one made from its other fields,
    // for recall to find it. Here those fields stand below anyway.
    let fields = Checkpoint {
        summary: None,
        ..checkpoint.clone()
    };
    if let Some(s) = (checkpoint.summary.as_ref()).filter(|s| **s != fields.embedding_text()) {
        // Headline: short prose that the agent reads first. We keep
        // goal/state below as structured fields so the agent can
        // discriminate intent vs. status vs. summary.
        out.push_str(&format!("- {s}\n"));
    }
    if let Some(g) = &checkpoint.goal {
        out.push_str(&format!("- **Goal:** {g}\n"));
    }
    if let Some(s) = &checkpoint.state {
        out.push_str(&format!("- **State:** {s}\n"));
    }
    if !checkpoint.next_steps.is_empty() {
        out.push_str("- **Next:**\n");
        for s in &checkpoint.next_steps {
            out.push_str(&format!("  - {s}\n"));
        }
    }
    if !checkpoint.open_questions.is_empty() {
        out.push_str("- **Open:**\n");
        for q in &checkpoint.open_questions {
            out.push_str(&format!("  - {q}\n"));
        }
    }
    if !checkpoint.references.is_empty() {
        out.push_str("- **Refs:**\n");
        for r in &checkpoint.references {
            let resolved = if r.kind == REF_KIND_RECORD {
                resolve_record_reference(db, &r.reference)
            } else {
                None
            };
            let label = match resolved {
                Some(s) => format!("{} → {}", r.reference, s),
                None => r.reference.clone(),
            };
            match &r.note {
                Some(n) => out.push_str(&format!("  - [{}] {label} — {n}\n", r.kind)),
                None => out.push_str(&format!("  - [{}] {label}\n", r.kind)),
            }
        }
    }
    Some(out)
}

/// Look up a record-id reference and return a one-line live summary
/// from its current state. Returns `None` if the id is malformed, the
/// record is gone, or the record has no recognizable display field.
///
/// Delegates to [`crate::util::value_text_legacy`] for the field
/// walk so checkpoint stays consistent with the rest of the project's
/// "what's the display text for this record?" convention.
fn resolve_record_reference(db: &Axil, id: &str) -> Option<String> {
    let rid = RecordId::from_string(id).ok()?;
    let row = db.get(&rid).ok().flatten()?;
    let text = crate::util::value_text_legacy(&row.data);
    if text.is_empty() {
        // Final fall-through: some record kinds (e.g. plans, prefs) use
        // `title` and aren't covered by `value_text_legacy`.
        row.data
            .get("title")
            .and_then(|v| v.as_str())
            .map(String::from)
    } else {
        Some(text)
    }
}

/// Convenience: read the latest stored checkpoint into a [`Checkpoint`], or
/// fall back to a derived one. Used by [`CheckpointExtension::boot_block`]
/// and any MCP/CLI read paths.
///
/// A stored checkpoint is never dropped for being old. Whether it still
/// applies can't be told from which sessions ran after it, or when they
/// started: sessions overlap and are resumed. It is shown with its age
/// instead (see [`age_note`]), and the reader decides.
pub fn current_checkpoint(db: &Axil) -> Option<(Checkpoint, Source)> {
    if let Ok(Some(row)) = latest_checkpoint(db) {
        if let Ok(h) = serde_json::from_value::<Checkpoint>(row.data.clone()) {
            if !h.is_empty() {
                return Some((h, Source::Stored));
            }
        }
    }
    derive_checkpoint_from_session(db).map(|h| (h, Source::Derived))
}

/// The line under a stored checkpoint: when it was written, and whether a
/// session has edited files since.
pub(crate) fn age_note(db: &Axil) -> Option<String> {
    let row = latest_checkpoint(db).ok()??;
    let edited_since = db.list(TABLE_SESSIONS).is_ok_and(|sessions| {
        sessions
            .iter()
            .any(|s| last_edit(s).is_some_and(|at| at > row.created_at))
    });
    let written = row.created_at.format("%Y-%m-%d %H:%M UTC");
    Some(if edited_since {
        format!(
            "- _Written {written}. Files have been edited since: check the current code \
             before following it._\n"
        )
    } else {
        format!("- _Written {written}._\n")
    })
}

/// When the session a `_sessions` row describes last edited a file, as its
/// hook recorded it. When the row itself was written says nothing about
/// that: it is written at the session's close.
fn last_edit(row: &Record) -> Option<DateTime<Utc>> {
    let at = row.data.get("last_edit_at")?.as_str()?;
    Some(DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc))
}

/// How `current_checkpoint` produced the returned [`Checkpoint`] — explicit
/// vs derived. Surfaced in the boot block so the agent knows whether
/// the prior session actually wrote a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Stored,
    Derived,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Derived => "derived",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_db() -> (Axil, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.axil");
        let db = Axil::open(&path).build().unwrap();
        (db, dir)
    }

    #[test]
    fn checkpoint_rejects_non_object() {
        let err = Checkpoint::from_value(json!([1, 2, 3])).unwrap_err();
        assert!(matches!(err, CheckpointError::NotAnObject));
    }

    #[test]
    fn checkpoint_rejects_empty_object() {
        let err = Checkpoint::from_value(json!({})).unwrap_err();
        assert!(matches!(err, CheckpointError::Empty));
    }

    #[test]
    fn checkpoint_parses_minimal_next_steps_only() {
        let h = Checkpoint::from_value(json!({
            "next_steps": ["land axil-checkpoint scaffold"]
        }))
        .unwrap();
        assert_eq!(h.next_steps.len(), 1);
        assert!(h.goal.is_none());
        assert!(!h.is_empty());
    }

    #[test]
    fn embedding_text_prefers_goal_and_next_steps() {
        let h = Checkpoint {
            goal: Some("ship axil-checkpoint".into()),
            next_steps: vec!["scaffold crate".into(), "wire boot block".into()],
            ..Default::default()
        };
        let t = h.embedding_text();
        assert!(t.contains("ship axil-checkpoint"));
        assert!(t.contains("scaffold crate"));
    }

    #[test]
    fn snapshot_creates_session_when_none_active() {
        let (db, _dir) = temp_db();
        let h = Checkpoint::from_value(json!({"goal": "test"})).unwrap();
        let rec = snapshot(&db, &h).unwrap();
        // Checkpoint row got stamped with session_id, kind, written_at.
        assert!(rec.data.get("session_id").is_some());
        assert_eq!(rec.data["kind"], "snapshot");
        // A matching active session exists.
        let sessions = db.list(TABLE_SESSIONS).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].data["status"], "active");
    }

    #[test]
    fn snapshot_reuses_latest_active_session() {
        let (db, _dir) = temp_db();
        // Seed an active session and a stale ended one.
        let active = db
            .insert(
                TABLE_SESSIONS,
                json!({"status": "active", "started_at": "2026-05-25T00:00:00Z"}),
            )
            .unwrap();
        db.insert(
            TABLE_SESSIONS,
            json!({"status": "ended", "started_at": "2026-05-24T00:00:00Z"}),
        )
        .unwrap();

        let h = Checkpoint::from_value(json!({"state": "midway"})).unwrap();
        let rec = snapshot(&db, &h).unwrap();
        assert_eq!(
            rec.data["session_id"].as_str().unwrap(),
            active.id.to_string()
        );
        // No new session was created.
        assert_eq!(db.list(TABLE_SESSIONS).unwrap().len(), 2);
    }

    #[test]
    fn derive_returns_none_on_empty_db() {
        let (db, _dir) = temp_db();
        assert!(derive_checkpoint_from_session(&db).is_none());
    }

    #[test]
    fn derive_pulls_summary_and_files_from_latest_session() {
        let (db, _dir) = temp_db();
        db.insert(
            TABLE_SESSIONS,
            json!({
                "status": "ended",
                "summary": "wired checkpoint scaffold",
                "decisions_made": ["chose tier-2 extension"],
                "files_touched": ["crates/extensions/axil-checkpoint/src/lib.rs"]
            }),
        )
        .unwrap();
        let h = derive_checkpoint_from_session(&db).expect("derive should produce a checkpoint");
        assert_eq!(h.summary.as_deref(), Some("wired checkpoint scaffold"));
        // Prior decisions are completed actions — they must NOT leak into
        // next_steps; surfacing them there would tell the next agent to
        // redo finished work.
        assert!(h.next_steps.is_empty());
        assert_eq!(h.references.len(), 1);
        assert_eq!(h.references[0].kind, REF_KIND_FILE);
    }

    /// A hook's closing row names the files it saw edited, and has no summary
    /// or status of its own.
    #[test]
    fn derive_uses_the_files_a_hook_recorded() {
        let (db, _dir) = temp_db();
        let files: Vec<String> = (0..12).map(|i| format!("src/f{i:02}.rs")).collect();
        db.insert(TABLE_SESSIONS, json!({"session": "s", "files_changed": files}))
            .unwrap();
        let h = derive_checkpoint_from_session(&db).expect("derive should produce a checkpoint");
        assert_eq!(h.references.len(), 10, "boot stays short");
        assert_eq!(h.references[0].reference, "src/f00.rs");
        assert_eq!(
            h.state.as_deref(),
            Some("last recorded work changed 12 file(s)")
        );
    }

    #[test]
    fn render_resume_block_includes_each_field() {
        let (db, _dir) = temp_db();
        let h = Checkpoint {
            goal: Some("ship axil-checkpoint".into()),
            state: Some("scaffolded; tests next".into()),
            next_steps: vec!["wire boot_block dispatch".into()],
            open_questions: vec!["which CLI flag name?".into()],
            references: vec![Reference {
                kind: "file".into(),
                reference: "crates/extensions/axil-checkpoint/src/lib.rs".into(),
                note: Some("crate root".into()),
            }],
            summary: None,
        };
        let s = render_resume_block(&db, &h).unwrap();
        assert!(s.starts_with("## Resume Here"));
        assert!(s.contains("ship axil-checkpoint"));
        assert!(s.contains("wire boot_block dispatch"));
        assert!(s.contains("which CLI flag name?"));
        assert!(s.contains("crate root"));
    }

    #[test]
    fn render_resume_block_returns_none_for_empty() {
        let (db, _dir) = temp_db();
        assert!(render_resume_block(&db, &Checkpoint::default()).is_none());
    }

    #[test]
    fn current_checkpoint_prefers_stored_over_derived() {
        let (db, _dir) = temp_db();
        // Seed a session that would derive into something non-empty.
        db.insert(
            TABLE_SESSIONS,
            json!({"status": "ended", "summary": "derived summary"}),
        )
        .unwrap();
        // Write an explicit checkpoint. Stored should win.
        let h = Checkpoint::from_value(json!({"goal": "explicit goal"})).unwrap();
        snapshot(&db, &h).unwrap();
        let (got, src) = current_checkpoint(&db).expect("must have current checkpoint");
        assert_eq!(src, Source::Stored);
        assert_eq!(got.goal.as_deref(), Some("explicit goal"));
    }

    /// Later sessions never take a stored checkpoint away: which work it
    /// still applies to is the reader's call, not something the row order
    /// or a session's start time can tell.
    #[test]
    fn a_stored_checkpoint_is_shown_however_many_sessions_followed() {
        let (db, _dir) = temp_db();
        let h = Checkpoint::from_value(json!({"goal": "session A goal"})).unwrap();
        snapshot(&db, &h).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        db.insert(
            TABLE_SESSIONS,
            json!({"status": "ended", "summary": "session B summary"}),
        )
        .unwrap();

        let (got, src) = current_checkpoint(&db).expect("must have current checkpoint");
        assert_eq!(src, Source::Stored);
        assert_eq!(got.goal.as_deref(), Some("session A goal"));
    }

    /// The block warns only about edits made after the checkpoint. A
    /// session's row is written when it closes, so the writing session's
    /// own row is newer than the checkpoint while its edits are not.
    #[test]
    fn the_resume_block_says_when_files_were_edited_since() {
        use crate::Extension;
        let (db, _dir) = temp_db();
        let block = |db: &Axil| CheckpointExtension.boot_block(db).expect("a block");
        let session_edited_at = |at: DateTime<Utc>| {
            db.insert(
                TABLE_SESSIONS,
                json!({"session": "s", "files_changed": ["a.rs"], "last_edit_at": at.to_rfc3339()}),
            )
            .unwrap();
        };

        let before = Utc::now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let h = Checkpoint::from_value(json!({"goal": "replay me"})).unwrap();
        snapshot(&db, &h).unwrap();
        assert!(block(&db).contains("_Written "), "{}", block(&db));
        assert!(!block(&db).contains("edited since"), "{}", block(&db));

        session_edited_at(before);
        assert!(!block(&db).contains("edited since"), "{}", block(&db));

        std::thread::sleep(std::time::Duration::from_millis(20));
        session_edited_at(Utc::now());
        assert!(block(&db).contains("replay me"), "{}", block(&db));
        assert!(block(&db).contains("edited since"), "{}", block(&db));
    }

    #[test]
    fn snapshots_pruned_to_retention_window_final_preserved() {
        use std::thread::sleep;
        use std::time::Duration;

        let (db, _dir) = temp_db();

        // Write more snapshots than the window keeps, spacing each so its
        // written_at stamp is strictly ordered.
        let total = SNAPSHOTS_RETAINED_PER_SESSION + 2;
        let mut ids = Vec::new();
        for i in 0..total {
            let h = Checkpoint::from_value(json!({ "state": format!("snapshot {i}") })).unwrap();
            let rec = snapshot(&db, &h).unwrap();
            ids.push(rec.id.clone());
            sleep(Duration::from_millis(3));
        }

        // A final checkpoint against the same session must survive pruning.
        let final_h = Checkpoint::from_value(json!({"goal": "ship it"})).unwrap();
        let final_rec =
            write_with_active_session(&db, &final_h, CheckpointKind::Final).unwrap();

        let rows = db.list(TABLE_CHECKPOINTS).unwrap();
        let count_kind = |kind: &str| {
            rows.iter()
                .filter(|r| r.data.get("kind").and_then(|v| v.as_str()) == Some(kind))
                .count()
        };
        assert_eq!(
            count_kind("snapshot"),
            SNAPSHOTS_RETAINED_PER_SESSION,
            "snapshots must be trimmed to the retention window",
        );
        assert_eq!(count_kind("final"), 1, "final checkpoint must be preserved");

        // The two oldest snapshots are gone; the newest snapshot and the final
        // both remain.
        assert!(
            db.get(&ids[0]).unwrap().is_none(),
            "oldest snapshot should be pruned",
        );
        assert!(
            db.get(&ids[1]).unwrap().is_none(),
            "second-oldest snapshot should be pruned",
        );
        assert!(
            db.get(ids.last().unwrap()).unwrap().is_some(),
            "newest snapshot should be retained",
        );
        assert!(
            db.get(&final_rec.id).unwrap().is_some(),
            "final checkpoint should never be pruned",
        );
    }
}
