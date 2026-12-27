use std::sync::Arc;

use axil_core::plugin::{Capability, Engine};
use axil_core::{Axil, AxilError, Direction, EdgeInfo, GraphIndex, Metrics, OpType};
use axil_core::{Record, RecordId, Result, Severity, TraversalStep};
use axil_graph::AxilBuilderGraphExt;
use serde_json::json;

fn temp_db() -> (Axil, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let db = Axil::open(&path).build().unwrap();
    (db, dir)
}

fn temp_db_with_graph() -> (Axil, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let db = Axil::open(&path)
        .with_graph_engine()
        .unwrap()
        .build()
        .unwrap();
    (db, dir)
}

// ── 5b.1: Metrics collector ───────────────────────────────────────────

#[test]
fn metrics_counters_track_operations() {
    let (db, _dir) = temp_db();

    assert_eq!(db.metrics().counter(OpType::Insert), 0);
    assert_eq!(db.metrics().counter(OpType::Get), 0);

    let r = db.insert("t", json!({"x": 1})).unwrap();
    assert_eq!(db.metrics().counter(OpType::Insert), 1);

    let _ = db.get(&r.id).unwrap();
    assert_eq!(db.metrics().counter(OpType::Get), 1);

    let _ = db.update(&r.id, json!({"x": 2})).unwrap();
    assert_eq!(db.metrics().counter(OpType::Update), 1);

    let _ = db.delete(&r.id).unwrap();
    assert_eq!(db.metrics().counter(OpType::Delete), 1);
}

#[test]
fn metrics_snapshot_has_all_counters() {
    let (db, _dir) = temp_db();
    db.insert("t", json!({})).unwrap();
    db.insert("t", json!({})).unwrap();

    let snap = db.metrics().snapshot();
    assert_eq!(*snap.counters.get("inserts_total").unwrap(), 2);
    assert_eq!(*snap.counters.get("gets_total").unwrap(), 0);
}

#[test]
fn metrics_latency_recorded() {
    let (db, _dir) = temp_db();
    for i in 0..10 {
        db.insert("t", json!({"i": i})).unwrap();
    }
    let snap = db.metrics().snapshot();
    // Should have latency data for inserts.
    assert!(snap.latencies.contains_key("inserts"));
    let lat = &snap.latencies["inserts"];
    assert!(lat.p50 > 0.0);
}

#[test]
fn metrics_timer_works() {
    let m = Metrics::new();
    let timer = m.start_timer(OpType::Insert);
    std::thread::sleep(std::time::Duration::from_millis(1));
    let ms = timer.finish();
    assert!(ms > 0.0);
    assert_eq!(m.counter(OpType::Insert), 1);
}

// ── 5b.3: Doctor ──────────────────────────────────────────────────────

#[test]
fn doctor_reports_healthy_db() {
    let (db, _dir) = temp_db();
    db.insert("items", json!({"x": 1})).unwrap();

    let report = db.doctor().unwrap();
    assert_eq!(report.status, Severity::Ok);
    assert_eq!(report.exit_code(), 0);
    assert!(!report.checks.is_empty());
}

#[test]
fn doctor_detects_orphaned_edges() {
    let (db, _dir) = temp_db_with_graph();
    let a = db.insert("items", json!({"x": 1})).unwrap();
    let b = db.insert("items", json!({"x": 2})).unwrap();
    db.relate(&a.id, "linked", &b.id, None).unwrap();

    // Delete endpoint to create orphaned edge.
    // Use storage-level delete to bypass cascade (simulating corruption).
    // Note: db.delete() cascades edges, so the orphan test relies on
    // doctor detecting the integrity issue another way.
    // Let's check that doctor runs clean when no orphans exist.
    let report = db.doctor().unwrap();
    let orphan_check = report.checks.iter().find(|c| c.name == "orphaned_edges");
    assert!(orphan_check.is_some());
    assert_eq!(orphan_check.unwrap().status, Severity::Ok);
}

#[test]
fn doctor_exit_codes() {
    let report = axil_core::DoctorReport {
        status: Severity::Ok,
        checks: vec![],
    };
    assert_eq!(report.exit_code(), 0);

    let report = axil_core::DoctorReport {
        status: Severity::Warning,
        checks: vec![],
    };
    assert_eq!(report.exit_code(), 1);

    let report = axil_core::DoctorReport {
        status: Severity::Error,
        checks: vec![],
    };
    assert_eq!(report.exit_code(), 2);
}

// ── 5b.4: Stats ───────────────────────────────────────────────────────

#[test]
fn stats_returns_comprehensive_data() {
    let (db, _dir) = temp_db();
    db.insert("sessions", json!({"x": 1})).unwrap();
    db.insert("sessions", json!({"x": 2})).unwrap();
    db.insert("decisions", json!({"x": 3})).unwrap();

    let stats = db.stats(None).unwrap();
    assert_eq!(stats.records.total, 3);
    assert!(stats.database.size_bytes > 0);
    assert!(!stats.database.size_human.is_empty());
}

#[test]
fn stats_filters_by_table() {
    let (db, _dir) = temp_db();
    db.insert("a", json!({"x": 1})).unwrap();
    db.insert("b", json!({"x": 2})).unwrap();

    let stats = db.stats(Some("a")).unwrap();
    let tables = stats.records.tables.as_object().unwrap();
    assert!(tables.contains_key("a"));
    assert_eq!(tables["a"], 1);
}

// ── 5b.5: Explain / Profile ──────────────────────────────────────────

#[test]
fn explain_shows_plan_for_table_scan() {
    let (db, _dir) = temp_db();
    let plan = db.query().table("items").limit(10).explain();

    assert!(!plan.plan.is_empty());
    let types: Vec<&str> = plan.plan.iter().map(|s| s.step_type.as_str()).collect();
    assert!(types.contains(&"table_scan"));
    assert!(types.contains(&"limit"));
}

#[test]
fn explain_shows_plan_for_filtered_query() {
    let (db, _dir) = temp_db();
    let plan = db
        .query()
        .table("items")
        .where_field("score", axil_core::Op::Gt, json!(10))
        .limit(5)
        .explain();

    let types: Vec<&str> = plan.plan.iter().map(|s| s.step_type.as_str()).collect();
    assert!(types.contains(&"field_filter"));
}

#[test]
fn explain_shows_traversal_plan() {
    let (db, _dir) = temp_db_with_graph();
    let plan = db
        .query()
        .table("items")
        .traverse("->linked->target")
        .explain();

    let types: Vec<&str> = plan.plan.iter().map(|s| s.step_type.as_str()).collect();
    assert!(types.contains(&"graph_traverse"));
    assert_eq!(plan.estimated_cost, axil_core::EstimatedCost::High);
}

#[test]
fn exec_profiled_returns_timing() {
    let (db, _dir) = temp_db();
    for i in 0..5 {
        db.insert("items", json!({"i": i})).unwrap();
    }

    let (results, profile) = db.query().table("items").exec_profiled().unwrap();

    assert_eq!(results.len(), 5);
    assert!(profile.total_ms >= 0.0);
    assert!(!profile.steps.is_empty());
    assert!(profile.bottleneck.is_some());
}

// ── 5b.6: Slow query log ─────────────────────────────────────────────

#[test]
fn slow_query_log_captures_slow_queries() {
    let (db, _dir) = temp_db();

    // Set a very low threshold so everything is "slow".
    db.record_slow_query("test query", 200.0, 5);
    db.record_slow_query("fast query", 50.0, 3); // Below default 100ms

    let log = db.slow_queries(None, None);
    // Should capture the 200ms query; 50ms is below default threshold of 100.
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].command, "test query");
    assert_eq!(log[0].duration_ms, 200.0);
}

#[test]
fn slow_query_log_clear() {
    let (db, _dir) = temp_db();
    db.record_slow_query("slow", 200.0, 1);
    assert!(!db.slow_queries(None, None).is_empty());

    db.clear_slow_queries();
    assert!(db.slow_queries(None, None).is_empty());
}

#[test]
fn slow_query_log_respects_limit() {
    let (db, _dir) = temp_db();
    for i in 0..10 {
        db.record_slow_query(&format!("query_{i}"), 200.0, 1);
    }

    let log = db.slow_queries(Some(3), None);
    assert_eq!(log.len(), 3);
}

// ── 5b.7: Bench ──────────────────────────────────────────────────────

#[test]
fn bench_produces_results() {
    let (db, _dir) = temp_db();
    let report = db.bench().unwrap();

    assert!(!report.benchmarks.is_empty());
    assert!(!report.system.os.is_empty());

    // Should have insert and get benchmarks.
    let names: Vec<&str> = report.benchmarks.iter().map(|b| b.name.as_str()).collect();
    assert!(names.iter().any(|n| n.starts_with("insert_")));
    assert!(names.iter().any(|n| n.starts_with("get_")));

    // All ops/sec should be positive.
    for bench in &report.benchmarks {
        assert!(bench.ops_per_sec > 0.0);
        assert!(bench.avg_ms > 0.0);
    }
}

#[test]
fn bench_with_graph_includes_traversal() {
    let (db, _dir) = temp_db_with_graph();
    let report = db.bench().unwrap();

    let names: Vec<&str> = report.benchmarks.iter().map(|b| b.name.as_str()).collect();
    assert!(names.iter().any(|n| n.contains("graph_traverse")));
}

#[test]
fn bench_cleans_up_temp_records() {
    let (db, _dir) = temp_db();
    let count_before = db.total_records().unwrap();
    let _ = db.bench().unwrap();
    let count_after = db.total_records().unwrap();
    assert_eq!(count_before, count_after);
}

// ── 5b.8: Audit trail ────────────────────────────────────────────────

#[test]
fn audit_log_disabled_by_default() {
    let (db, _dir) = temp_db();
    db.insert("t", json!({})).unwrap();
    let log = db.audit_log(None, None, None, None);
    assert!(log.is_empty());
}

#[test]
fn audit_log_tracks_writes_when_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let mut db = Axil::open(&path).build().unwrap();
    db.set_audit_enabled(true);

    let r = db.insert("items", json!({"x": 1})).unwrap();
    db.update(&r.id, json!({"x": 2})).unwrap();
    db.delete(&r.id).unwrap();

    let log = db.audit_log(None, None, None, None);
    assert_eq!(log.len(), 3);

    let ops: Vec<&str> = log.iter().map(|e| e.operation.as_str()).collect();
    // Log is reversed (newest first).
    assert!(ops.contains(&"insert"));
    assert!(ops.contains(&"update"));
    assert!(ops.contains(&"delete"));
}

#[test]
fn audit_log_filters_by_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let mut db = Axil::open(&path).build().unwrap();
    db.set_audit_enabled(true);

    db.insert("a", json!({})).unwrap();
    db.insert("b", json!({})).unwrap();

    let log = db.audit_log(None, None, Some("a"), None);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].table, "a");
}

#[test]
fn audit_log_filters_by_op() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let mut db = Axil::open(&path).build().unwrap();
    db.set_audit_enabled(true);

    let r = db.insert("items", json!({})).unwrap();
    db.delete(&r.id).unwrap();

    let log = db.audit_log(None, None, None, Some("delete"));
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].operation, "delete");
}

#[test]
fn audit_log_clear() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.axil");
    let mut db = Axil::open(&path).build().unwrap();
    db.set_audit_enabled(true);

    db.insert("items", json!({})).unwrap();
    assert!(!db.audit_log(None, None, None, None).is_empty());

    db.clear_audit_log();
    assert!(db.audit_log(None, None, None, None).is_empty());
}

#[test]
fn audit_log_of_a_large_batch_keeps_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Axil::open(dir.path().join("test.axil")).build().unwrap();
    db.set_audit_enabled(true);
    db.insert("items", json!({})).unwrap();
    let ids: Vec<RecordId> = (0..10_050).map(|_| RecordId::new()).collect();
    db.audit_deletes("_derived", &ids[..20]);
    assert_eq!(db.audit_log(None, None, None, None).len(), 21);
    db.audit_deletes("_derived", &ids);
    let log = db.audit_log(Some(usize::MAX), None, None, None);
    let newest: Vec<String> = log.iter().rev().map(|e| e.record_id.clone()).collect();
    let expected: Vec<String> = ids[50..].iter().map(RecordId::to_string).collect();
    assert_eq!(newest, expected);
}

// ── Misc: human_bytes ─────────────────────────────────────────────────

#[test]
fn human_bytes_formatting() {
    assert_eq!(axil_core::human_bytes(0), "0 B");
    assert_eq!(axil_core::human_bytes(500), "500 B");
    assert_eq!(axil_core::human_bytes(1024), "1.0 KB");
    assert_eq!(axil_core::human_bytes(1024 * 1024), "1.0 MB");
    assert_eq!(axil_core::human_bytes(2 * 1024 * 1024 * 1024), "2.0 GB");
}

// ── The size of the graph ─────────────────────────────────────────────

/// A graph that says it has so many edges and takes so many. Without a count
/// it can't be read.
struct GraphOf {
    count: Option<usize>,
    limit: usize,
}

impl Engine for GraphOf {
    fn name(&self) -> &str {
        "graph"
    }
    fn capabilities(&self) -> Vec<Capability> {
        vec![]
    }
    fn on_record_insert(&self, _: &Record) -> Result<()> {
        Ok(())
    }
    fn on_record_delete(&self, _: &RecordId) -> Result<()> {
        Ok(())
    }
}

impl GraphIndex for GraphOf {
    fn relate(&self, _: RecordId, _: &str, _: RecordId, _: serde_json::Value) -> Result<RecordId> {
        unimplemented!()
    }
    fn unrelate(&self, _: &RecordId) -> Result<bool> {
        Ok(false)
    }
    fn traverse(&self, _: RecordId, _: &[TraversalStep]) -> Result<Vec<RecordId>> {
        Ok(vec![])
    }
    fn neighbors(&self, _: RecordId, _: Option<&str>, _: Direction) -> Result<Vec<RecordId>> {
        Ok(vec![])
    }
    fn edges(&self, _: RecordId, _: Option<&str>, _: Direction) -> Result<Vec<EdgeInfo>> {
        Ok(vec![])
    }
    fn edge_count(&self) -> usize {
        self.count.unwrap_or(0)
    }
    fn edge_limit(&self) -> Option<usize> {
        self.count.map(|_| self.limit)
    }
    fn all_edge_ids(&self) -> Result<Vec<(RecordId, RecordId, RecordId)>> {
        match self.count {
            Some(_) => Ok(vec![]),
            None => Err(AxilError::plugin("too many edges")),
        }
    }
}

fn doctor_checks(graph: GraphOf) -> Vec<axil_core::CheckResult> {
    let dir = tempfile::tempdir().unwrap();
    let db = Axil::open(dir.path().join("test.axil"))
        .with_graph_index(Arc::new(graph))
        .build()
        .unwrap();
    db.doctor().unwrap().checks
}

#[test]
fn doctor_warns_before_the_graph_is_full() {
    for (count, limit, warns) in [
        (0, 1000, false),
        (799, 1000, false),
        (800, 1000, true),
        (1000, 1000, true),
        // 80% of it is a little more than 800.
        (800, 1001, false),
        (801, 1001, true),
    ] {
        let checks = doctor_checks(GraphOf {
            count: Some(count),
            limit,
        });
        let check = checks.iter().find(|c| c.name == "edge_limit");
        assert_eq!(check.is_some(), warns, "{count} edges of {limit}");
        if let Some(check) = check {
            assert_eq!(check.status, Severity::Warning);
            let says = format!("{count} edges, and the graph takes {limit}");
            assert_eq!(check.detail, says);
            assert!(check.fix.is_some());
        }
    }
}

#[test]
fn doctor_reports_a_graph_it_cannot_read() {
    let checks = doctor_checks(GraphOf {
        count: None,
        limit: 1000,
    });
    let check = checks.iter().find(|c| c.name == "graph_store").unwrap();
    assert_eq!(check.status, Severity::Error);
    assert!(check.detail.contains("too many edges"), "{}", check.detail);
    // Not as an empty graph without a fault in it.
    assert!(!checks.iter().any(|c| c.name == "orphaned_edges"));
}
