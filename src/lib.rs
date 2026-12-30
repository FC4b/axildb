//! # Axil — cognitive memory for AI agents, embedded in your program.
//!
//! The crate root is the core: the storage engine, record types, recall, and
//! the extensibility SPI. Everything else is a module behind the Cargo feature
//! of the same name, except where noted:
//!
//! | Tier | Modules |
//! |---|---|
//! | Engines | `vector` (with `embed` for the local model), `graph`, `fts`, `timeseries` |
//! | Extensions | `memory`, `indexer`, `scip`, `docs` (`deps`), `checkpoint`, `cache`, `workspace` (always), `sync` and `atlas_proto` (`sync`), `judge` (`decide`) |
//! | Registry | `bundle` (always): the built-in Extensions |
//! | Adapters | `mcp`, `ql`, `runtime` (`wasm-host`), and the `axil` program (`cli`) |
//!
//! The default features build the program. As a library, take what you need:
//!
//! ```toml
//! axildb = { version = "4", default-features = false, features = ["vector", "graph"] }
//! ```
//!
//! ```
//! # fn main() -> axildb::Result<()> {
//! # let dir = tempfile::tempdir().unwrap();
//! let db = axildb::Axil::open(dir.path().join("memory.axil")).build()?;
//! let stored = db.insert("decisions", serde_json::json!({"summary": "one package"}))?;
//! assert_eq!(db.get(&stored.id)?.unwrap().data["summary"], "one package");
//! # Ok(())
//! # }
//! ```
//!
//! ## Stability surface (the 1.0 contract)
//!
//! Axil deliberately splits its API into a **stable outer SPI** that third
//! parties build against, and an **unstable inner Engine API** that core owns.
//! This asymmetry is what lets Axil add, drop, or swap storage Engines freely
//! while third-party Extensions/Adapters keep compiling.
//!
//! **Stable (semver-locked at 1.0) — extend Axil through these:**
//! - [`Extension`] + support types: [`CliSurface`], [`CliSubcommand`], [`CliArg`],
//!   [`CliInvocation`], [`CliOutput`], [`McpSurface`], [`McpTool`], [`McpCall`],
//!   [`Dispatch`], [`Hit`], [`RefreshOpts`], [`RefreshReport`] (see [`extension`]).
//! - [`Adapter`], [`Protocol`], [`compose_cli_surface`], [`compose_mcp_surface`],
//!   [`dispatch_cli`], [`dispatch_mcp`] (see [`adapter`]).
//! - The [`Axil`] builder + query/recall methods Extensions and Adapters call.
//!
//! The structs third parties construct or receive are `#[non_exhaustive]` with
//! constructors/builders, so fields can grow without a breaking change.
//!
//! **Unstable (no semver guarantee — upstream-or-fork):** everything in
//! [`plugin`] — [`Engine`], [`VectorIndex`], [`GraphIndex`], [`SearchIndex`],
//! [`TimeSeriesIndex`], [`TextEmbedder`], [`Capability`]. These are the Engine
//! (Tier-1) substrate the master coordinator drives directly.
//!
//! See `docs/src/extending/overview.md` for the three-tier taxonomy.

pub mod ab_test;
pub mod activation;
pub mod adapter;
pub mod auto_capture;
pub mod beliefs;
pub mod bench_metrics;
pub mod boot;
pub mod brain;
pub mod branch;
pub mod code_refs;
pub mod code_symbols;
pub mod config;
pub mod consolidation;
pub mod contradiction;
#[cfg(feature = "encryption")]
pub mod crypto;
pub mod db;
pub mod decide;
pub mod detectors;
pub mod diag;
pub mod diagnostics;
pub mod entity;
pub mod error;
#[cfg(feature = "event-log")]
pub mod event_log;
pub mod extension;
pub mod feedback;
pub mod gazetteer;
pub mod importance;
pub mod inference;
pub mod lineage;
pub mod llm;
#[cfg(feature = "llm-http")]
pub mod llm_http;
pub mod metrics;
pub mod open_guard;
pub mod otel;
pub mod piece_vectors;
pub mod plugin;
pub mod portable;
pub mod prefetch;
pub mod projects;
pub mod query;
pub mod query_class;
pub mod record;
pub mod remember;
pub mod scoring;
pub mod simhash;
pub mod snapshot;
pub mod storage;
pub mod temporal;
pub mod token;
pub mod tiering;
pub mod util;
pub mod worker;
pub mod write_buffer;

// Engines (Tier 1).
#[cfg(feature = "fts")]
pub mod fts;
#[cfg(feature = "graph")]
pub mod graph;
#[cfg(feature = "timeseries")]
pub mod timeseries;
#[cfg(feature = "vector")]
pub mod vector;

// Extensions (Tier 2), and the registry of the built-in ones.
#[cfg(feature = "sync")]
pub mod atlas_proto;
pub mod bundle;
#[cfg(feature = "cache")]
pub mod cache;
#[cfg(feature = "checkpoint")]
pub mod checkpoint;
#[cfg(feature = "deps")]
pub mod docs;
#[cfg(feature = "files")]
pub mod files;
#[cfg(feature = "indexer")]
pub mod indexer;
#[cfg(feature = "decide")]
pub mod judge;
#[cfg(feature = "memory")]
pub mod memory;
#[cfg(feature = "scip")]
pub mod scip;
#[cfg(feature = "sync")]
pub mod sync;
#[deprecated(
    since = "4.5.0",
    note = "Axil itself no longer uses workspaces: see `projects`, the map of a user's projects"
)]
pub mod workspace;

// Adapters (Tier 3). The program, `axil`, is in `src/cli/`.
#[cfg(feature = "mcp")]
pub mod mcp;
#[cfg(feature = "ql")]
pub mod ql;
pub mod runtime;

// Re-export primary types for convenience.
pub use boot::{
    collect_extension_blocks, BootContext, BootOptions, BootSection, BOOT_SCHEMA_VERSION,
    DEFAULT_TOKEN_BUDGET,
};
pub use config::{
    absolute_path, default_config_toml, find_config_file, get_config_value, home_dir,
    load_config_from, load_lifecycle_checked_from, load_lifecycle_from, set_config_string_array,
    set_config_value, AxilConfig, CompactMode, DatabaseConfig, DebugConfig, DecayConfig, DevConfig,
    DiagnoseConfig, EnginesConfig, ExtensionsConfig, FtsConfig, HealingConfig, IndexConfig,
    LifecycleConfig, LifecycleLoad, MetricsHealingConfig, OptimizeConfig, PluginConfig,
    RuntimeConfig, TableLifecycle, TimeseriesConfig,
};
pub use contradiction::{
    JudgedPair, PossibleContradiction, ReviewOptions, ReviewReport, CONTRADICTION_REVIEW_TABLE,
    DEFAULT_REVIEW_TABLES,
};
pub use db::{
    companion_path, drop_engine_companion, is_database_file_name, is_expired_record,
    is_superseded_record, is_valid_space_name, AutoLinkReport, Axil, AxilBuilder,
    CanonicalPublisher, DatabaseInfo, HealReport, OwnerReembedReport, PrewarmReport,
    VectorSpaceFactory, VectorSpaceInfo, WarmUpReport, SCIP_ALIAS_TABLE,
};
pub use decide::{PairJudge, PairVerdict};
pub use diagnostics::{
    human_bytes, BenchReport, BenchResult, CheckResult, CompactReport, DataQualitySection,
    DatabaseMeta, DatabaseStats, DegradedEngine, DoctorReport, DropEngineReport, HealAction,
    HealthReport, HealthSections, IndexSection, IndexStats as DiagIndexStats, MetricTrend,
    MetricsHistoryEntry, PerformanceSection, ProblemDetection, Recommendation, RecordStats,
    SelfHealReport, Severity, StorageSection, SystemInfo, TrendReport, VectorRebuildReport,
};
pub use error::{AxilError, Result};
pub use metrics::{
    AuditEntry, LatencyPercentiles, Metrics, MetricsSnapshot, OpType, SlowQueryEntry,
};
pub use portable::{
    export_to_writer, import_from_reader, EmbeddingVerification, ExportOptions, ExportStats,
    ImportOptions, ImportReport,
};
pub use plugin::{
    parse_path, Capability, Direction, EdgeInfo, GraphIndex, GraphState, Engine, SearchIndex,
    TextEmbedder, TimeBucket, TimeSeriesIndex, TraversalStep, VectorIndex,
};

// extensibility contracts (Tier 2 + Tier 3).
pub use adapter::{
    compose_cli_surface, compose_mcp_surface, dispatch_cli, dispatch_mcp, Adapter, Protocol,
};
pub use extension::{
    CliArg, CliInvocation, CliOutput, CliSubcommand, CliSurface, Dispatch, Extension, Hit, McpCall,
    McpSurface, McpTool, RefreshOpts, RefreshReport,
};
pub use open_guard::{open_guard, set_open_guard, without_open_guard, OpenGuard};
pub use query::{
    graph_boost, EstimatedCost, Op, PlanStep, ProfileStep, QueryBuilder, QueryPlan, QueryProfile,
    SortDirection,
};
pub use query_class::{classify_query, IdentifierKind, QueryClass};
pub use record::{Record, RecordId};
pub use remember::{
    DecisionInput, ErrorInput, RememberResult, ResolveInput, ResolveResult, WriteSource,
};
pub use scoring::{
    DedupConfig, QtcConfig, RecallConfig, RecallResult, ScoreExplanation, ScoreWeights,
    SignalValues,
};
pub use storage::TableIndexState;
pub use storage::{EntityKeyIndexRebuild, EntityKeyIndexStatus, EntityKeyLookup, Storage};
#[cfg(feature = "cdc")]
pub use storage::{ChangeEntry, SyncMeta};
#[cfg(feature = "event-log")]
pub use event_log::{DeltaPage, EventCursor, SemanticEvent};

// Re-exports
pub use llm::{
    LlmConfig, LlmLimits, LlmProvider, LlmRateLimiter, LlmResponse, LlmUsage, LlmUsageTracker,
    NoLlm,
};
#[cfg(feature = "llm-http")]
pub use llm_http::HttpLlm;

// Re-exports
pub use consolidation::{
    check_conflict, compute_confidence, judge_conflict, SUPERSEDE_CANDIDATE_FLOOR,
    consolidate_facts, detect_conflict_confidence,
    ConfidenceScore, ConflictConfidence, ConflictResult, ConsolidatedFact,
};
pub use entity::{extract_entities, extract_entities_with, Entity, EntityType};
pub use feedback::{FeedbackEntry, FeedbackStore};
pub use gazetteer::Gazetteer;
pub use inference::{InferenceEngine, InferenceRule, InferredFact};
pub use prefetch::{MaterializedRecall, PrefetchEngine, QueryLogEntry, QueryPattern};
pub use temporal::{parse_temporal, temporal_boost, TemporalTarget, TimeRange};
pub use token::{
    CharsPerTokenEstimator, TokenEstimator, CHARS_PER_TOKEN as TOKEN_CHARS_PER_TOKEN,
    DEFAULT_TOKEN_ESTIMATOR,
};
#[cfg(feature = "real-tokenizer")]
pub use token::{TokenError, TokenizersEstimator};

// Re-exports — benchmark metrics and A/B testing
pub use ab_test::{compare_configs, AbTestConfig, AbTestResult};
pub use bench_metrics::{
    competitor_baselines, compute_mem_efficiency, format_memscore,
    BenchmarkResult as RecallBenchmarkResult, ComparisonReport, CompetitorResult,
};

// Re-exports — activation-level scoring
pub use activation::{
    activation_boost, compute_bump, compute_stats as compute_activation_stats, decayed_activation,
    get_activation, get_last_accessed, ActivationConfig, ActivationDistribution, ActivationStats,
    DEFAULT_ACTIVATION, DEFAULT_ACTIVATION_WEIGHT, DEFAULT_BOOST, DEFAULT_HALF_LIFE_DAYS,
};

// Re-exports — write buffer (deferred indexing)
pub use write_buffer::{WriteBuffer, WriteBufferConfig};

// Re-exports — tiered memory
pub use tiering::{classify_tier, tier_distribution, MemoryTier, TierConfig, TierStats};

// Re-exports — snapshots. The three functions are deprecated (unwired, redundant
// with the branch API); the re-export stays for backward compat until removal, so
// silence the deprecation lint at this intentional re-export site.
#[allow(deprecated)]
pub use snapshot::{create_snapshot, list_snapshots, restore_snapshot, SnapshotMeta};

// Re-exports — brain (full agent brain)
pub use brain::{
    belief_history, classify_trust, doubt_record, extract_provenance, migrate_provenance_all,
    migrate_provenance_record, project_model_generate, project_model_set, project_model_show,
    remember, revise_beliefs, run_brain_eval, run_needle_eval, self_note, self_profile,
    user_contract_list, user_contract_set, verify_record, why_recalled, why_remembered,
    why_revised, BeliefRevisionAction, BeliefRevisionResult, BrainEvalReport, MemoryScope,
    MemorySource, MemoryType, NeedleEvalReport, NeedleResult, Observation, PipelineAction,
    PipelineOutcome, Provenance, TrustTier, WhyRecalled,
    WhyRemembered, WhyRevised,
};

// Re-exports — worker, branching
pub use branch::{
    branch_create, branch_delete, branch_diff, branch_list, branch_merge, branch_switch,
    BranchDiff, MergeReport, MergeStrategy,
};
pub use detectors::{run_all_detectors, DetectorResult};
pub use worker::{AxilWorker, MaintenanceThread, WorkerReport};
