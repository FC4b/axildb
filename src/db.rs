use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::diagnostics::{
    self, BenchReport, BenchResult, CheckResult, DatabaseMeta, DatabaseStats, DoctorReport,
    RecordStats, Severity,
};
use crate::error::{AxilError, Result};
use crate::extension::Extension;
use crate::metrics::{AuditEntry, Metrics, OpType, SlowQueryEntry};
use crate::piece_vectors::UnembeddedPieces;
use crate::plugin::{
    Direction, EdgeInfo, GraphIndex, Engine, SearchIndex, TextEmbedder, TimeSeriesIndex,
    TraversalStep, VectorIndex,
};
use crate::record::{Record, RecordId};
use crate::storage::Storage;

/// Scoped-alias table. Distinct from `memory`'s
/// `_entity_aliases` (which uses the `{entity, alias}` schema for
/// natural-language aliasing) — these two tables have incompatible row
/// shapes and must not be merged.
pub const SCIP_ALIAS_TABLE: &str = "_scip_aliases";
const RECALL_CHUNKS_TABLE: &str = "_recall_chunks";
/// Candidates recall draws before scoring: vector search and FTS each fetch
/// twice this many hits. Fixed rather than scaled by `top_k`, so every
/// `top_k` up to this size ranks the same pool and returns a prefix of the
/// same list. 80 is the pool a top-10 recall used to get; on the dogfood eval
/// a pool of 40 cost top-10 recall a question.
const RECALL_CANDIDATE_POOL: usize = 80;

/// Candidates closest to the query by vector that graph proximity measures
/// links to (see `compute_graph_proximity`).
const GRAPH_SEEDS: usize = 10;

/// Table-name prefix of the code index: proxies, file / module / project
/// summaries and the code-ref reverse index. Its writers embed rows into the
/// default vector index for code-search, which shares that index with memory
/// recall; recall's vector stage passes over them (see
/// [`Axil::recall_vector_hits`]).
const CODE_INDEX_TABLE_PREFIX: &str = "_idx_";

/// Notes of an index run: `ids` of rows that are to get a vector later. None of
/// those is missing one (see `indexer::later_vectors`).
pub(crate) const TABLE_VECTORS_WAITING: &str = "_idx_vectors_waiting";

/// Marker row written once after `migrate_entity_canonical_id` finishes.
/// Presence of the marker lets `Axil::open()` skip the full-table scan
/// on every subsequent open.
const ENTITY_MIGRATION_MARKER: &str = "entity_canonical_id_v1";

/// Known companion file suffixes for file discovery.
const COMPANION_SUFFIXES: &[(&str, &str)] = &[
    (".vec", "vector"),
    (".graph", "graph"),
    (".ts", "timeseries"),
    (".fts", "fts"),
];

/// Build a companion file path by appending a suffix to the base database path.
pub fn companion_path(base: &Path, suffix: &str) -> PathBuf {
    let mut p = base.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

/// Suffixes of the other files Axil derives from a database path: the FTS
/// rebuild's swap directories, the mmap vector file, the branch lock,
/// snapshots, the prefetch cache, the vector store a re-embed builds and the
/// lock it holds, and the vector store backup earlier re-embeds left.
const DERIVED_SUFFIXES: &[&str] = &[
    ".fts.old",
    ".fts.new",
    ".mmap",
    ".branch-lock",
    ".snapshots",
    ".prefetch-cache",
    ".vec-rebuild",
    ".reembed-lock",
    ".reembed-bak",
];

/// Whether `name` is a file or directory Axil keeps beside the database whose
/// core file is named `db_name`: the core file, its engine companions, the
/// other files derived from its path, named vector spaces
/// (`<db>.vec.<space>`), and branches (`<db>.branch.<name>`, staged as
/// `<db>.branch.<name>.staging-<pid>-<nonce>` while being created) with all
/// of theirs. A file that merely starts with the name, like
/// `memory.axil.helpers.ts`, is not.
pub fn is_database_file_name(db_name: &str, name: &str) -> bool {
    if name == db_name {
        return true;
    }
    let Some(rest) = name.strip_prefix(db_name) else {
        return false;
    };
    let mut suffixes = COMPANION_SUFFIXES
        .iter()
        .map(|(suffix, _)| *suffix)
        .chain(DERIVED_SUFFIXES.iter().copied());
    if suffixes.any(|suffix| suffix == rest) {
        return true;
    }
    if let Some(space) = rest.strip_prefix(".vec.") {
        return is_valid_space_name(space);
    }
    if let Some(branch) = rest.strip_prefix(".branch.") {
        let branch_name = branch.split('.').next().unwrap_or_default();
        if crate::branch::validate_branch_name(branch_name).is_err() {
            return false;
        }
        let base = format!("{db_name}.branch.{branch_name}");
        let staging = name
            .strip_prefix(&base)
            .and_then(|rest| rest.strip_prefix(".staging-"))
            .and_then(|rest| rest.split('.').next())
            .filter(|token| {
                !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            });
        return is_database_file_name(&base, name)
            || staging.is_some_and(|token| {
                is_database_file_name(&format!("{base}.staging-{token}"), name)
            });
    }
    false
}

/// Map an Engine role or bare companion suffix to its canonical `(role, suffix)`.
///
/// Accepts the role (`vector`/`graph`/`timeseries`/`fts`) or the suffix with or
/// without a leading dot (`vec`/`.vec`, `graph`, `ts`/`.ts`, `fts`). `None` for
/// anything else.
fn resolve_engine_suffix(engine: &str) -> Option<(&'static str, &'static str)> {
    match engine.trim_start_matches('.') {
        "vec" | "vector" => Some(("vector", ".vec")),
        "graph" => Some(("graph", ".graph")),
        "ts" | "timeseries" => Some(("timeseries", ".ts")),
        "fts" => Some(("fts", ".fts")),
        _ => None,
    }
}

/// Delete the companion file/dir left behind by a removed Engine.
///
/// When an Engine is dropped (e.g. the binary is rebuilt without its feature,
/// or it is listed in `[engines] disabled`), its companion file becomes an
/// orphan the core can no longer interpret. This removes it cleanly. `engine`
/// accepts the role (`vector`/`graph`/`timeseries`/`fts`) or the bare companion
/// suffix (`vec`/`graph`/`ts`/`fts`); the core `.axil` file is never touched.
///
/// Idempotent: a missing companion reports `existed: false` rather than erroring.
/// Operate on a database that is **not currently open with this Engine attached**
/// that is why the CLI never opens the DB on the `--drop-engine` path.
pub fn drop_engine_companion(
    base: &Path,
    engine: &str,
) -> Result<crate::diagnostics::DropEngineReport> {
    let (role, suffix) = resolve_engine_suffix(engine).ok_or_else(|| {
        crate::error::AxilError::InvalidQuery(format!(
            "unknown engine `{engine}` — expected one of: vector, graph, timeseries, fts"
        ))
    })?;
    let path = companion_path(base, suffix);

    let (existed, bytes_freed) = if path.is_dir() {
        let size = dir_size(&path);
        std::fs::remove_dir_all(&path)
            .map_err(|e| crate::error::AxilError::Storage(Box::new(e)))?;
        (true, size)
    } else if path.exists() {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        std::fs::remove_file(&path).map_err(|e| crate::error::AxilError::Storage(Box::new(e)))?;
        (true, size)
    } else {
        (false, 0)
    };

    Ok(crate::diagnostics::DropEngineReport {
        engine: role.to_string(),
        suffix: suffix.to_string(),
        path: path.display().to_string(),
        existed,
        bytes_freed,
    })
}

/// Information about a database and its plugins.
#[derive(Debug)]
pub struct DatabaseInfo {
    /// Base database path.
    pub path: PathBuf,
    /// All files belonging to this database with their roles.
    pub files: Vec<(PathBuf, String, u64)>,
    /// Total size in bytes across all files.
    pub total_size: u64,
    /// Total record count.
    pub total_records: usize,
    /// Tables with their record counts.
    pub tables: Vec<(String, usize)>,
    /// Per-plugin statistics, keyed by plugin name (e.g. "vector", "graph", "fts").
    /// Each value is a JSON object with plugin-specific stats.
    /// Only populated for plugins that were attached when the database was opened.
    pub plugins: BTreeMap<String, Value>,
}

/// Report returned by `Axil::heal()`.
#[derive(Debug, Default)]
pub struct HealReport {
    /// Daily summaries created from old records.
    pub daily_summaries_created: usize,
    /// Original records purged after daily summarization.
    pub records_purged: usize,
    /// Weekly summaries created from old daily summaries.
    pub weekly_summaries_created: usize,
    /// Daily summaries purged after weekly consolidation.
    pub daily_summaries_purged: usize,
}

/// What [`Axil::embed_vector_owners`] embedded, by kind of row.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct OwnerReembedReport {
    /// Memory records: every one insert embeds, whether it had a vector or
    /// not.
    pub memory: usize,
    /// Rows of the internal tables whose writers embed them (code index,
    /// dependency docs, recall chunks, checkpoints) that had a vector.
    pub internal: usize,
    /// Other rows that had a vector, embedded from their searchable text.
    pub other: usize,
    /// Rows that had a vector but carry no text to embed (a vector the caller
    /// supplied): they are left without one.
    pub dropped: usize,
    /// Rows whose embedding failed.
    pub failed: usize,
    /// The first embedding failure, when there was one.
    pub first_error: Option<String>,
}

impl OwnerReembedReport {
    /// Rows that got a vector.
    pub fn embedded(&self) -> usize {
        self.memory + self.internal + self.other
    }
}

/// Builder for configuring and opening an Axil database.
pub struct AxilBuilder {
    path: PathBuf,
    plugins: Vec<Box<dyn Engine>>,
    vector_index: Option<Arc<dyn VectorIndex>>,
    embedder: Option<Arc<dyn TextEmbedder>>,
    graph_index: Option<Arc<dyn GraphIndex>>,
    timeseries_index: Option<Arc<dyn TimeSeriesIndex>>,
    fts_index: Option<Arc<dyn SearchIndex>>,
    llm_provider: Option<Arc<dyn crate::llm::LlmProvider>>,
    llm_config: crate::llm::LlmConfig,
    canonical_publisher: Option<Arc<dyn CanonicalPublisher>>,
    /// Factory for opening named vector spaces (additive; see
    /// [`VectorSpaceFactory`]). `None` leaves named-space operations unavailable
    /// while the default vector index behaves exactly as before.
    vector_space_factory: Option<Arc<dyn VectorSpaceFactory>>,
    /// registered Tier-2 Extensions.
    extensions: Vec<Arc<dyn Extension>>,
    /// Per-table lifecycle policy override. `None` = load from the nearest
    /// `axil.toml` at build time.
    lifecycle: Option<crate::config::LifecycleConfig>,
    /// Auto-supersede similarity threshold override. `None` = load
    /// `healing.supersede_similarity_threshold` from the nearest `axil.toml`
    /// at build time (default 0.92).
    supersede_threshold: Option<f32>,
    /// Set by FTS plugin when schema migration required a rebuild.
    pub needs_fts_reindex: bool,
    /// Open the core store read-only (no single-writer lock), serving committed
    /// records while another process holds the writable handle.
    read_only: bool,
    /// Engines the adapter found on disk but could not attach.
    degraded_engines: Vec<crate::diagnostics::DegradedEngine>,
    /// Known names for entity extraction. `None` = built on first use (see
    /// [`Axil::entity_gazetteer`]).
    entity_gazetteer: Option<crate::gazetteer::Gazetteer>,
    /// Leave notes of deletes made while the vector store was detached for a
    /// later open instead of applying them at build; see
    /// [`AxilBuilder::defer_vector_delete_notes`].
    defer_vector_delete_notes: bool,
    /// Optional encryption-at-rest cipher for core record bodies, applied to the
    /// `Storage` handle at [`AxilBuilder::build`] time. `None` means cleartext
    /// bodies — the default. Available only under the off-by-default
    /// `encryption` feature; see [`crate::crypto`] for the honest scope.
    #[cfg(feature = "encryption")]
    cipher: Option<crate::crypto::Cipher>,
}

/// Best-effort sink for canonical IDs published to a workspace control
/// plane (Atlas v0.2+). Implementations should never block the calling
/// `insert` thread — fire-and-forget over a channel or background task.
/// Errors are intentionally swallowed: Atlas is advisory, never on the
/// critical path.
pub trait CanonicalPublisher: Send + Sync {
    fn publish(&self, canonical_id: &str);
}

/// Descriptor for one named vector space (see [`Axil::vector_spaces`]).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VectorSpaceInfo {
    /// Space name (validated `[a-z0-9_-]{1,32}`).
    pub name: String,
    /// Vector dimension bound to this space on first write.
    pub dimensions: usize,
    /// Number of vectors currently stored in the space.
    pub count: usize,
}

/// Opener for named vector spaces backed by companion files
/// (`<db>.axil.vec.<name>`).
///
/// The core doesn't construct a concrete [`VectorIndex`] itself (the HNSW
/// engine is an Engine like any other), so the adapter that knows how to build
/// one registers a factory via
/// [`AxilBuilder::with_vector_space_factory`]. Named spaces are additive: the
/// default/unnamed vector index ([`Axil::add_vector`], [`Axil::similar_to_vector`])
/// never consults a factory and is unaffected when one is absent.
pub trait VectorSpaceFactory: Send + Sync {
    /// Open — creating when `dim` is `Some` — the named space for the database
    /// at `main_path`.
    ///
    /// `dim = Some(d)` binds/validates dimension `d` (first write path);
    /// `dim = None` opens an existing space for reading (its stored dimension
    /// governs) and errors if the space does not exist. Each opened space owns
    /// an independent companion file, so a caller must not open the same space
    /// twice concurrently — [`Axil`] caches opened spaces to honor this.
    fn open_space(
        &self,
        main_path: &Path,
        space: &str,
        dim: Option<usize>,
    ) -> Result<Arc<dyn VectorIndex>>;

    /// Names of persisted named spaces for the database at `main_path`, without
    /// opening them (a cheap directory scan of `<main_path>.vec.<name>`).
    fn space_names(&self, main_path: &Path) -> Result<Vec<String>>;

    /// Cheap metadata probe for one named space: `(dimensions, vector count)`.
    ///
    /// Must not take a writable handle, load vectors, or build a search
    /// index — listings call this per space, so it has to stay proportional
    /// to metadata, not store size. Errors if the space does not exist.
    fn space_meta(&self, main_path: &Path, space: &str) -> Result<(usize, usize)>;

    /// Remove `id`'s vector from a named space that is not currently open,
    /// if the space holds one.
    ///
    /// Record deletes fan out to every named space, so this runs once per
    /// space per delete. The default opens the space — loading every vector —
    /// and deletes through the index; engines with a durable store should
    /// override it to delete the entry directly.
    fn remove_from_space(&self, main_path: &Path, space: &str, id: &RecordId) -> Result<()> {
        self.open_space(main_path, space, None)?.on_record_delete(id)
    }

    /// [`VectorSpaceFactory::remove_from_space`] for many ids, opening the
    /// space once.
    fn remove_many_from_space(
        &self,
        main_path: &Path,
        space: &str,
        ids: &[RecordId],
    ) -> Result<()> {
        self.open_space(main_path, space, None)?
            .on_records_delete(ids)
    }
}

/// True if `name` is a valid vector-space name (`[a-z0-9_-]{1,32}`).
///
/// Names become companion-file suffixes, so the rule is shared by the API
/// validator here and the engine's directory-scan filter — keep them one
/// implementation.
pub fn is_valid_space_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Validate a vector-space name, with the failure as an [`AxilError`].
fn validate_space_name(space: &str) -> Result<()> {
    if is_valid_space_name(space) {
        Ok(())
    } else {
        Err(AxilError::InvalidQuery(format!(
            "invalid vector space name '{space}': must match [a-z0-9_-]{{1,32}}"
        )))
    }
}

impl AxilBuilder {
    /// Get the database path this builder was configured with.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Register a vector index plugin for vector search.
    ///
    /// An index that refuses the embedding model given to it
    /// ([`VectorIndex::refusal`]) is not attached; the refusal is recorded as
    /// a degraded engine ([`Axil::degraded_engines`]) instead.
    pub fn with_vector_index(mut self, index: Box<dyn VectorIndex>) -> Self {
        if let Some(refusal) = index.refusal() {
            self.degraded_engines.push(refusal);
            return self;
        }
        self.vector_index = Some(Arc::from(index));
        self
    }

    /// Register a text embedder for text-to-vector conversion.
    ///
    /// Required for `embed_field()`, `embed_text()`, and `similar_to()`.
    /// Not needed for raw vector operations (`add_vector`, `similar_to_vector`).
    pub fn with_embedder(mut self, embedder: Box<dyn TextEmbedder>) -> Self {
        self.embedder = Some(Arc::from(embedder));
        self
    }

    /// Register a factory for named vector spaces (`<db>.axil.vec.<name>`).
    ///
    /// Additive: the default/unnamed vector index is unaffected. Once set,
    /// [`Axil::add_vector_in`], [`Axil::similar_in`], [`Axil::get_vector_in`],
    /// and [`Axil::vector_spaces`] can open per-space companion files on demand.
    pub fn with_vector_space_factory(mut self, factory: Arc<dyn VectorSpaceFactory>) -> Self {
        self.vector_space_factory = Some(factory);
        self
    }

    /// Register a plugin that provides both vector indexing and text embedding.
    ///
    /// Convenience for plugins like `VectorEngine` that implement both traits.
    /// A plugin that refuses the embedding model given to it is recorded as a
    /// degraded engine instead, as in [`AxilBuilder::with_vector_index`].
    pub fn with_vector_and_embedder<T>(mut self, plugin: T) -> Self
    where
        T: VectorIndex + TextEmbedder + 'static,
    {
        if let Some(refusal) = plugin.refusal() {
            self.degraded_engines.push(refusal);
            return self;
        }
        let arc = Arc::new(plugin);
        self.vector_index = Some(arc.clone());
        self.embedder = Some(arc);
        self
    }

    /// Register a graph index plugin for graph traversal.
    pub fn with_graph_index(mut self, index: Arc<dyn GraphIndex>) -> Self {
        self.graph_index = Some(index);
        self
    }

    /// Register a time-series index plugin for time-range queries.
    pub fn with_timeseries_index(mut self, index: Arc<dyn TimeSeriesIndex>) -> Self {
        self.timeseries_index = Some(index);
        self
    }

    /// Register a full-text search index plugin.
    pub fn with_fts_index(mut self, index: Arc<dyn SearchIndex>) -> Self {
        self.fts_index = Some(index);
        self
    }

    /// Deprecated: this is a no-op. Use `AxilBuilderGraphExt::with_graph_engine()`
    /// from the `graph` module to enable graph support.
    #[deprecated(note = "use axil_graph::AxilBuilderGraphExt::with_graph_engine() instead")]
    pub fn with_graph(self) -> Self {
        self
    }

    /// Register an LLM provider for enhanced intelligence.
    ///
    /// When set, LLM-enhanced code paths (entity extraction, consolidation,
    /// query understanding) will use this provider. Without it, all features
    /// fall back to algorithmic implementations.
    pub fn with_llm(mut self, provider: Arc<dyn crate::llm::LlmProvider>) -> Self {
        self.llm_provider = Some(provider);
        self
    }

    /// Set LLM configuration (limits, pricing, etc.).
    pub fn with_llm_config(mut self, config: crate::llm::LlmConfig) -> Self {
        self.llm_config = config;
        self
    }

    /// Set the per-table lifecycle policy explicitly.
    ///
    /// When not called, [`AxilBuilder::build`] loads `[lifecycle]` from the
    /// `axil.toml` nearest the database file, so CLI/MCP/library opens all
    /// honor the same policy without extra wiring.
    pub fn with_lifecycle(mut self, lifecycle: crate::config::LifecycleConfig) -> Self {
        self.lifecycle = Some(lifecycle);
        self
    }

    /// Use `gazetteer` for the known names entity extraction finds on insert
    /// ([`Axil::auto_link`]), instead of building one from the project on
    /// first use (see [`Axil::entity_gazetteer`]).
    pub fn with_entity_gazetteer(mut self, gazetteer: crate::gazetteer::Gazetteer) -> Self {
        self.entity_gazetteer = Some(gazetteer);
        self
    }

    /// Set the auto-supersede similarity threshold explicitly (0.0–1.0;
    /// values above 1.0 effectively disable auto-supersede).
    ///
    /// When not called, [`AxilBuilder::build`] loads
    /// `healing.supersede_similarity_threshold` from the `axil.toml` nearest
    /// the database file (default 0.92).
    pub fn with_supersede_threshold(mut self, threshold: f32) -> Self {
        self.supersede_threshold = Some(threshold);
        self
    }

    /// Register a custom plugin.
    pub fn with_engine(mut self, plugin: Box<dyn Engine>) -> Self {
        self.plugins.push(plugin);
        self
    }

    /// Register a Tier-2 Extension by value.
    ///
    /// The Extension's [`Extension::id`] and [`Extension::table_prefixes`]
    /// are validated against already-registered Extensions. The call
    /// panics on duplicate ids or overlapping table prefixes — both are
    /// builder-time programmer errors, not runtime conditions.
    pub fn with_extension<E>(self, ext: E) -> Self
    where
        E: Extension + 'static,
    {
        self.with_extension_arc(Arc::new(ext))
    }

    /// Register a Tier-2 Extension that is already wrapped in
    /// `Arc<dyn Extension>`.
    ///
    /// Useful for hosts that load Extensions dynamically (or hold them
    /// behind a trait object for any other reason) — same validation
    /// and panic semantics as [`AxilBuilder::with_extension`].
    pub fn with_extension_arc(mut self, ext: Arc<dyn Extension>) -> Self {
        let id = ext.id().to_string();
        if self.extensions.iter().any(|e| e.id() == id) {
            panic!(
                "axil: extension id `{id}` registered twice — each \
                 Extension::id() must be unique within a database",
            );
        }
        for prefix in ext.table_prefixes() {
            for existing in &self.extensions {
                for existing_prefix in existing.table_prefixes() {
                    if prefix_overlaps(prefix, existing_prefix) {
                        panic!(
                            "axil: extension `{id}` claims table prefix \
                             `{prefix}` which overlaps with extension \
                             `{}` prefix `{existing_prefix}` — table \
                             prefixes must be disjoint",
                            existing.id(),
                        );
                    }
                }
            }
        }
        self.extensions.push(ext);
        self
    }

    /// Register a workspace-control-plane sink for canonical IDs.
    ///
    /// Each `_entities` insert with a non-empty `canonical_id` will fire
    /// `publisher.publish(canonical_id)` after the storage commit. The
    /// publisher contract is best-effort and non-blocking — all errors
    /// are swallowed inside the publisher implementation, so a missing
    /// or unreachable Atlas never affects local writes.
    pub fn with_canonical_publisher(mut self, publisher: Arc<dyn CanonicalPublisher>) -> Self {
        self.canonical_publisher = Some(publisher);
        self
    }

    /// Open the core store read-only, without taking the exclusive
    /// single-writer lock.
    ///
    /// The resulting handle serves committed records (get/list/recall) and
    /// every mutation fails with [`AxilError::Busy`](crate::AxilError::Busy).
    /// redb's read-only open requests a shared lock that cannot coexist with a
    /// live writer's exclusive lock, so this also fails with `Busy` while a
    /// writer is active — it is a fallback for the gap between short-lived
    /// writer sessions, not a way to read through a live writer. The file must
    /// already exist — a read-only open never creates it.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Leave notes of deletes made while the vector store was detached (see
    /// [`Axil::delete`]) for a later open, instead of applying them when this
    /// handle is built. Applying them writes to the vector store, so opens
    /// that must not change the database (diagnostics, dry runs) set this.
    pub fn defer_vector_delete_notes(mut self, defer: bool) -> Self {
        self.defer_vector_delete_notes = defer;
        self
    }

    /// Record that an Engine's companion file exists but could not be attached.
    ///
    /// Adapters call this instead of silently skipping the Engine, so the
    /// built handle can report it: [`Axil::degraded_engines`], `doctor`, and
    /// `detect_problems` all surface it.
    pub fn with_degraded_engine(mut self, engine: crate::diagnostics::DegradedEngine) -> Self {
        self.degraded_engines.push(engine);
        self
    }

    /// Attach an encryption-at-rest cipher to the core record store.
    ///
    /// When set, every core record body is sealed with XChaCha20-Poly1305 before
    /// it is written and unsealed on read; `.vec` embeddings and `.fts` tokens
    /// stay cleartext (see [`crate::crypto`] for the honest scope). Available
    /// only under the off-by-default `encryption` feature. Construct the cipher
    /// from a key source via [`Cipher::from_env`](crate::crypto::Cipher::from_env),
    /// [`Cipher::from_key_file`](crate::crypto::Cipher::from_key_file), or
    /// [`Cipher::resolve`](crate::crypto::Cipher::resolve) — keys never touch the
    /// `.axil` file.
    ///
    /// ```no_run
    /// # #[cfg(feature = "encryption")]
    /// # fn demo() -> axildb::error::Result<()> {
    /// use axildb::{Axil, crypto::Cipher};
    /// let db = Axil::open("./memory.axil")
    ///     .with_cipher(Cipher::from_env()?) // reads AXIL_ENC_KEY
    ///     .build()?;
    /// # let _ = db;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "encryption")]
    pub fn with_cipher(mut self, cipher: crate::crypto::Cipher) -> Self {
        self.cipher = Some(cipher);
        self
    }

    /// Open the database and return the handle.
    pub fn build(self) -> Result<Axil> {
        let needs_fts_reindex = self.needs_fts_reindex;
        let defer_vector_delete_notes = self.defer_vector_delete_notes;
        let storage = if self.read_only {
            Storage::open_read_only(&self.path)?
        } else {
            Storage::open(&self.path)?
        };
        // Attach the encryption cipher (if configured) to the freshly opened
        // core store before any read/write goes through it, so bodies seal and
        // unseal transparently. An explicit `with_cipher` wins; otherwise fall
        // back to the process-wide default installed by the adapter — that
        // fallback is what covers raw `Axil::open(path).build()` opens this code
        // can't reach (core-internal `branch_merge`, the workspace fan-out).
        // No-op without the `encryption` feature — the rebinding is cfg'd out
        // and the default build stays byte-identical.
        #[cfg(feature = "encryption")]
        let storage = match self.cipher.or_else(crate::crypto::default_cipher) {
            Some(cipher) => storage.with_cipher(cipher),
            None => storage,
        };
        let llm_usage = Arc::new(crate::llm::LlmUsageTracker::new(
            self.llm_config.cost_per_1m_input,
            self.llm_config.cost_per_1m_output,
        ));
        let llm_rate_limiter = Arc::new(crate::llm::LlmRateLimiter::new(
            self.llm_config.limits.clone(),
        ));
        // Resolve lifecycle policy + supersede threshold: an explicit builder
        // value wins; otherwise the `axil.toml` nearest the database governs
        // (same walk-up search the CLI uses), so every open path — CLI, MCP,
        // embedded — enforces the same policy.
        let config_dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        let (lifecycle, lifecycle_warnings) = match self.lifecycle {
            Some(explicit) => (explicit, Vec::new()),
            None => {
                let loaded = crate::config::load_lifecycle_checked_from(config_dir);
                warn_config_once(&loaded.warnings);
                (loaded.config, loaded.warnings)
            }
        };
        // The same file supplies the handle's other tunables: the event log
        // and the slow-query threshold have no builder override, so every open
        // path picks them up here (the post-build setters still override).
        let file_config = match crate::config::load_config_from(config_dir) {
            Ok(cfg) => cfg,
            Err(e) => {
                warn_config_once(&[format!(
                    "{e}; every setting in that file is ignored and defaults apply \
                     ([lifecycle] entries still fail safe)"
                )]);
                crate::config::AxilConfig::default()
            }
        };
        let supersede_threshold = self
            .supersede_threshold
            .unwrap_or(file_config.healing.supersede_similarity_threshold as f32);
        // `AXIL_SLOW_QUERY_LOG=0` turns the log off for this process. Agent
        // hooks set it on their lookups: logging a slow read is a write, and
        // a hook's reads must never write under the harness's kill timeout.
        let slow_query_threshold_ms =
            if std::env::var("AXIL_SLOW_QUERY_LOG").is_ok_and(|v| v == "0") {
                f64::INFINITY
            } else {
                file_config.debug.slow_query_threshold_ms as f64
            };
        #[cfg(feature = "event-log")]
        let event_log_enabled = file_config.healing.event_log;
        let vector_store_detached =
            self.vector_index.is_none() && companion_path(&self.path, ".vec").exists();
        let db = Axil {
            path: self.path,
            storage,
            plugins: self.plugins,
            vector_index: self.vector_index,
            embedder: self.embedder,
            graph_index: self.graph_index,
            timeseries_index: self.timeseries_index,
            fts_index: self.fts_index,
            llm_provider: self.llm_provider,
            llm_usage,
            llm_rate_limiter,
            metrics: Arc::new(Metrics::new()),
            vector_space_factory: self.vector_space_factory,
            vector_space_cache: std::sync::RwLock::new(std::collections::HashMap::new()),
            slow_query_threshold_ms,
            audit_enabled: std::sync::atomic::AtomicBool::new(false),
            log_counter: std::sync::atomic::AtomicU64::new(0),
            feedback_store: crate::feedback::FeedbackStore::new(),
            new_piece_vectors: parking_lot::Mutex::default(),
            canonical_publisher: self.canonical_publisher,
            extensions: std::sync::RwLock::new(self.extensions),
            lifecycle,
            lifecycle_warnings,
            degraded_engines: self.degraded_engines,
            vector_store_detached,
            supersede_threshold,
            entity_gazetteer: self
                .entity_gazetteer
                .map(std::sync::OnceLock::from)
                .unwrap_or_default(),
            #[cfg(feature = "event-log")]
            event_log_enabled: std::sync::atomic::AtomicBool::new(event_log_enabled),
            #[cfg(feature = "event-log")]
            event_cursor: crate::event_log::EventCursor::new(),
        };

        // Backfill `_entities.canonical_id` for rows written before the
        // schema gained the field. Skipped after the first successful run
        // via a marker row in `_axil_migrations` — without the marker this
        // would full-scan `_entities` on every open. Fresh DBs (no
        // `_entities` table) skip both the scan and the marker write so
        // we don't materialize system tables for nothing. A read-only handle
        // can't write the marker, so skip the migration entirely — the writer
        // process owns it.
        if !db.storage.is_read_only() && db.entities_table_nonempty() && !db.entity_migration_done()
        {
            let _ = db
                .migrate_entity_canonical_id()
                .and_then(|_| db.mark_entity_migration_done());
        }

        // Vectors of records deleted while the store was detached. Reading the
        // (normally absent) note table is the whole cost of an open with
        // nothing pending. A read-only handle leaves them to the writer, and
        // an inspection open to a later one.
        if db.vector_index.is_some() && !db.storage.is_read_only() && !defer_vector_delete_notes {
            if let Err(e) = db.apply_pending_vector_deletes() {
                crate::diagln!(
                    "axil: warning: removing the vectors of records deleted while the \
                     vector store was unavailable failed: {e}. The next open retries."
                );
            }
        }

        // Auto-reindex FTS if schema migration rebuilt the index. Never on a
        // read-only handle (it can't write the index, and the writer owns it).
        if needs_fts_reindex && !db.storage.is_read_only() {
            if let Some(ref fi) = db.fts_index {
                let mut reindex_count = 0usize;
                let mut reindex_errors = 0usize;
                let tables = db.storage.tables().unwrap_or_default();
                for table in &tables {
                    if let Ok(records) = db.storage.list(table, usize::MAX, 0) {
                        for record in &records {
                            match fi.on_record_insert(record) {
                                Ok(()) => reindex_count += 1,
                                Err(_) => reindex_errors += 1,
                            }
                        }
                    }
                }
                if reindex_errors > 0 {
                    crate::diagln!(
                        "axil: FTS schema migration reindexed {reindex_count} records, {reindex_errors} errors. Run `axil heal --reindex` to retry."
                    );
                }
            }
        }

        Ok(db)
    }
}

/// Print each `axil.toml` warning to stderr, once per process.
///
/// A malformed lifecycle entry already fails safe (the table gets the most
/// protective policy), and an unreadable file falls back to defaults, but the
/// author must still learn that the file does not say what they meant.
/// Callers commonly discard config errors (`.ok()`), so the builder reports
/// them itself; deduped so a process that opens many handles warns once.
fn warn_config_once(warnings: &[String]) {
    static WARNED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    if warnings.is_empty() {
        return;
    }
    let seen = WARNED.get_or_init(Default::default);
    let mut seen = match seen.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    for warning in warnings {
        if seen.insert(warning.clone()) {
            crate::diagln!("axil: warning: {warning}");
        }
    }
}

/// true if two table prefixes overlap (one is a prefix of
/// the other, or they're equal). Used by [`AxilBuilder::with_extension`]
/// to reject conflicting Extension registrations at build time.
fn prefix_overlaps(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Share of embeddable records missing a vector above which `doctor` and
/// `detect_problems` report an error rather than a warning.
const EMBEDDING_GAP_ERROR_RATIO: f64 = 0.10;

/// How the writer of an internal table builds the text it embeds for a row.
#[derive(Debug, Clone, Copy)]
enum EmbeddedText {
    /// One field's text.
    Field(&'static str),
    /// `"{label}: {body}"`, from two fields.
    Labeled {
        label: &'static str,
        body: &'static str,
    },
}

/// An internal table whose writer embeds its rows into the default vector
/// index (see [`EMBEDDED_TABLES`]).
#[derive(Debug)]
struct EmbeddedTable {
    table: &'static str,
    text: EmbeddedText,
    /// Whether `doctor` counts the table's rows that have no vector and
    /// `axil heal --embed-internal` gives them one. Every table's rows are
    /// re-embedded by a rebuild under another model either way.
    reconciled: bool,
}

/// Internal tables whose writers embed their rows into the default vector
/// index, and the text each embeds: the one source of that text. Writers
/// embed through [`Axil::embed_row`], which reads it from here, and so do
/// a rebuild under another model ([`Axil::embed_vector_owners`]) and
/// reconciliation, so a row is never re-embedded from other text than its
/// writer's.
///
/// `_` tables skip the insert-time auto-embed, so their writers embed rows
/// themselves and ignore a failure. A row written while the vector store was
/// unavailable therefore never gets a vector, unless reconciliation knows
/// which text its writer embeds. The writers: the indexer (proxies, file /
/// module / project summaries), dep-docs ingest, recall chunking in this
/// file, checkpoints, the answer cache, and the memory types (episodes,
/// sessions, entity facts, procedures, preferences).
const EMBEDDED_TABLES: &[EmbeddedTable] = &[
    EmbeddedTable {
        table: "_idx_code_proxies",
        text: EmbeddedText::Field("proxy_text"),
        reconciled: true,
    },
    EmbeddedTable {
        table: "_idx_files",
        text: EmbeddedText::Field("summary"),
        reconciled: true,
    },
    EmbeddedTable {
        table: "_idx_modules",
        text: EmbeddedText::Field("summary"),
        reconciled: true,
    },
    EmbeddedTable {
        table: "_idx_project",
        text: EmbeddedText::Field("summary"),
        reconciled: true,
    },
    EmbeddedTable {
        table: "_dep_docs",
        text: EmbeddedText::Field("content"),
        reconciled: true,
    },
    EmbeddedTable {
        table: RECALL_CHUNKS_TABLE,
        text: EmbeddedText::Field("content"),
        reconciled: true,
    },
    EmbeddedTable {
        table: "_checkpoint_records",
        text: EmbeddedText::Field("summary"),
        reconciled: true,
    },
    // The cache matches a question against the questions it has answered,
    // so it embeds the question alone, never the answer.
    EmbeddedTable {
        table: "_cache_entries",
        text: EmbeddedText::Field("question"),
        reconciled: false,
    },
    EmbeddedTable {
        table: "_episodes",
        text: EmbeddedText::Field("summary"),
        reconciled: false,
    },
    EmbeddedTable {
        table: "_sessions",
        text: EmbeddedText::Field("summary"),
        reconciled: false,
    },
    // Entity facts; the rows entity extraction writes have no fact.
    EmbeddedTable {
        table: "_entities",
        text: EmbeddedText::Labeled {
            label: "entity",
            body: "fact",
        },
        reconciled: false,
    },
    EmbeddedTable {
        table: "_procedures",
        text: EmbeddedText::Labeled {
            label: "pattern_name",
            body: "description",
        },
        reconciled: false,
    },
    EmbeddedTable {
        table: "_preferences",
        text: EmbeddedText::Labeled {
            label: "key",
            body: "value",
        },
        reconciled: false,
    },
];

/// What restoring the vectors of reconciled [`EMBEDDED_TABLES`] rows changes,
/// said wherever `doctor` and `detect_problems` report rows without one, so
/// nobody backfills them blindly. The dogfood figure is
/// `benchmarks/results/dogfood-recall-2026-10-14-recall-skips-code-vectors-after.json`
/// against `…-after-embedded.json`.
const INTERNAL_EMBED_EFFECT: &str = "embedding them changes rankings: code-search ranks \
     code-index rows by their vectors, and dep-doc, recall-chunk and checkpoint vectors \
     compete with memories in recall. Memory recall passes over code-index vectors: on the \
     dogfood eval (snap-prefix, 2026-10-14) restoring 2,962 of them left it unchanged";

/// Rows of [`EMBEDDED_TABLES`] tables that [`Axil::reembed_missing_internal`]
/// and [`Axil::embed_vector_owners`] embed and commit together.
const REEMBED_BATCH: usize = 32;

/// Rows missing from the default vector index, from one scan
/// ([`Axil::embedding_gap`]). Memory records and the embedded internal tables
/// are counted apart: they fail for different reasons and a share of one says
/// nothing about the other.
#[derive(Debug, Default)]
struct EmbeddingGap {
    /// Memory records (the insert gate, [`Axil::is_embeddable`]) without a
    /// vector.
    missing: usize,
    /// Memory records the insert gate embeds.
    embeddable: usize,
    /// `(table, missing, rows)` for each reconciled [`EMBEDDED_TABLES`] table
    /// with at least one row without a vector.
    internal: Vec<(&'static str, usize, usize)>,
    /// Rows of the code index whose vector is still to be made. They count as
    /// having one above.
    waiting: usize,
}

impl EmbeddingGap {
    fn is_empty(&self) -> bool {
        self.missing == 0 && self.internal.is_empty()
    }

    /// How bad the gap is. Memory records follow
    /// [`Axil::embedding_gap_severity`]. Internal rows alone are a warning:
    /// they stay findable by keyword, and restoring them moves recall
    /// rankings (see [`Axil::reembed_missing_internal`]), so it is a call to
    /// make, not an error to clear.
    fn severity(&self) -> Severity {
        if self.missing > 0 {
            Axil::embedding_gap_severity(self.missing, self.embeddable)
        } else {
            Severity::Warning
        }
    }

    /// The `heal` that closes this gap.
    fn fix(&self) -> &'static str {
        match (self.missing > 0, !self.internal.is_empty()) {
            (true, true) => "axil heal --reindex --embed-internal",
            (false, true) => "axil heal --embed-internal",
            _ => "axil heal --reindex",
        }
    }

    /// `"3 of 40 _idx_code_proxies row(s), 1 of 9 _dep_docs row(s)"`, or
    /// `None` when every internal row has its vector.
    fn internal_summary(&self) -> Option<String> {
        (!self.internal.is_empty()).then(|| {
            self.internal
                .iter()
                .map(|(table, missing, rows)| format!("{missing} of {rows} {table} row(s)"))
                .collect::<Vec<_>>()
                .join(", ")
        })
    }
}

/// Share of the default vector index belonging to no record above which
/// `doctor` and `detect_problems` report an error rather than a warning.
const ORPHANED_VECTOR_ERROR_RATIO: f64 = 0.10;

/// Maximum audit log entries before auto-rotation.
const MAX_AUDIT_ENTRIES: usize = 10_000;

/// Maximum slow query log entries.
const MAX_SLOW_QUERIES: usize = 1_000;

/// Main database handle. All operations go through here.
pub struct Axil {
    path: PathBuf,
    storage: Storage,
    plugins: Vec<Box<dyn Engine>>,
    vector_index: Option<Arc<dyn VectorIndex>>,
    embedder: Option<Arc<dyn TextEmbedder>>,
    graph_index: Option<Arc<dyn GraphIndex>>,
    timeseries_index: Option<Arc<dyn TimeSeriesIndex>>,
    fts_index: Option<Arc<dyn SearchIndex>>,
    /// Optional LLM provider for enhanced intelligence.
    llm_provider: Option<Arc<dyn crate::llm::LlmProvider>>,
    /// Session-level LLM usage tracker.
    llm_usage: Arc<crate::llm::LlmUsageTracker>,
    /// Rate limiter for LLM calls.
    llm_rate_limiter: Arc<crate::llm::LlmRateLimiter>,
    metrics: Arc<Metrics>,
    /// Factory for opening named vector spaces on demand (additive, see
    /// [`VectorSpaceFactory`]).
    vector_space_factory: Option<Arc<dyn VectorSpaceFactory>>,
    /// Named vector spaces opened this session, keyed by name. Cached so a
    /// space's companion file is opened at most once per handle (redb allows a
    /// single writable handle per file per process) and repeated writes/reads
    /// reuse the live index.
    vector_space_cache: std::sync::RwLock<std::collections::HashMap<String, Arc<dyn VectorIndex>>>,
    slow_query_threshold_ms: f64,
    audit_enabled: std::sync::atomic::AtomicBool,
    /// Monotonic counter for generating unique log keys within a session.
    log_counter: std::sync::atomic::AtomicU64,
    /// Relevance feedback store.
    feedback_store: crate::feedback::FeedbackStore,
    /// Piece vectors that recalls made and nobody has kept yet (see
    /// [`Axil::keep_new_piece_vectors`]), as [`Storage`] stores them. Recalls
    /// use them from here too: on a handle that serves only recalls that must
    /// not write, they would otherwise be made again each time.
    new_piece_vectors: parking_lot::Mutex<std::collections::HashMap<RecordId, Vec<u8>>>,
    /// Optional Atlas canonical-ID publisher.
    canonical_publisher: Option<Arc<dyn CanonicalPublisher>>,
    /// Registered Tier-2 Extensions. Behind a lock so plugins that need a live
    /// `Axil` handle (WASM plugins) can register *after* the database is open,
    /// not only at builder time.
    extensions: std::sync::RwLock<Vec<Arc<dyn Extension>>>,
    /// Per-table lifecycle policy (auto-supersede / decay / compaction
    /// opt-outs), resolved at build time.
    lifecycle: crate::config::LifecycleConfig,
    /// Problems found in the `[lifecycle]` section this handle loaded (empty
    /// for an explicit [`AxilBuilder::with_lifecycle`]). Surfaced by `doctor`.
    lifecycle_warnings: Vec<String>,
    /// Engines found on disk that the adapter could not attach.
    degraded_engines: Vec<crate::diagnostics::DegradedEngine>,
    /// The default vector store (`<db>.vec`) exists but no vector index is
    /// attached: it failed to open, `[engines] disabled` lists it, or the
    /// caller opened without it. A delete cannot reach that store, so it
    /// notes the id for the next handle that attaches it.
    vector_store_detached: bool,
    /// Auto-supersede similarity threshold, resolved at build time from
    /// `healing.supersede_similarity_threshold` (default 0.92).
    supersede_threshold: f32,
    /// Known names for entity extraction, built on first use.
    entity_gazetteer: std::sync::OnceLock<crate::gazetteer::Gazetteer>,
    /// Runtime gate for the durable semantic event log. Off by default even when
    /// the `event-log` feature is compiled in — it is a write-amplifier, so the
    /// caller opts in: `[healing] event_log = true` in the nearest `axil.toml`
    /// (read at build time) or [`Axil::set_event_log_enabled`].
    #[cfg(feature = "event-log")]
    event_log_enabled: std::sync::atomic::AtomicBool,
    /// Monotonic ULID cursor source for the event tape. Same-millisecond events
    /// still sort in commit order.
    #[cfg(feature = "event-log")]
    event_cursor: crate::event_log::EventCursor,
}

impl Axil {
    /// Start building a database at the given path.
    ///
    /// The installed open guard runs first (see [`crate::open_guard`]), before
    /// anything touches the database's files.
    pub fn open(path: impl AsRef<Path>) -> AxilBuilder {
        crate::open_guard(path.as_ref());
        AxilBuilder {
            path: path.as_ref().to_path_buf(),
            plugins: Vec::new(),
            vector_index: None,
            embedder: None,
            graph_index: None,
            timeseries_index: None,
            fts_index: None,
            llm_provider: None,
            llm_config: crate::llm::LlmConfig::default(),
            canonical_publisher: None,
            vector_space_factory: None,
            extensions: Vec::new(),
            lifecycle: None,
            supersede_threshold: None,
            needs_fts_reindex: false,
            read_only: false,
            degraded_engines: Vec::new(),
            entity_gazetteer: None,
            defer_vector_delete_notes: false,
            #[cfg(feature = "encryption")]
            cipher: None,
        }
    }

    /// Tier-2 Extensions registered with [`AxilBuilder::with_extension`].
    ///
    /// Returns an empty slice if no Extensions are registered.
    /// Adapters (CLI, MCP, HTTP, …) iterate this to discover the
    /// CLI surfaces, MCP tools, boot blocks, and per-file recall
    /// contributions each Extension provides.
    pub fn extensions(&self) -> Vec<Arc<dyn Extension>> {
        self.extensions
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Register a Tier-2 Extension on an already-open database.
    ///
    /// Native Extensions register at builder time via
    /// [`AxilBuilder::with_extension`]; this is the post-build path for
    /// Extensions that need a live `Axil` handle to construct — notably WASM
    /// plugins loaded from `.axil/plugins/`, whose host imports call back into
    /// *this* database. Enforces the same disjoint-id / disjoint-prefix
    /// invariants as the builder, but returns an error rather than panicking
    /// since it runs at runtime, not at programmer-controlled build time.
    pub fn register_extension(&self, ext: Arc<dyn Extension>) -> Result<()> {
        // Prefixes reserved by Axil core + built-in engines/extensions. A
        // runtime (WASM) Extension may not declare a prefix overlapping these,
        // even when the owning built-in isn't registered in *this* build — so an
        // untrusted plugin can't claim a core/engine table by declaring its
        // prefix while the legitimate owner is absent. (Built-in Extensions
        // register via the builder, not this path, so they're unaffected.)
        const RESERVED_TABLE_PREFIXES: &[&str] = &[
            // core memory tables
            "decisions",
            "errors",
            "context",
            "sessions",
            "rules",
            // core / engine / built-in-extension internal tables
            "_entities",
            "_entity_aliases",
            "_summaries",
            "_beliefs",
            "_idx_",
            "_scip_",
            "_dep_",
            "_checkpoint_",
            "_recall",
        ];

        let mut exts = self
            .extensions
            .write()
            .map_err(|_| AxilError::plugin("extensions registry lock poisoned"))?;
        let id = ext.id();
        if exts.iter().any(|e| e.id() == id) {
            return Err(AxilError::plugin(format!(
                "extension id `{id}` is already registered"
            )));
        }
        for prefix in ext.table_prefixes() {
            if let Some(reserved) = RESERVED_TABLE_PREFIXES
                .iter()
                .find(|r| prefix_overlaps(prefix, r))
            {
                return Err(AxilError::plugin(format!(
                    "extension `{id}` table prefix `{prefix}` is reserved by Axil core/engines \
                     (overlaps `{reserved}`) — choose a distinct, more specific prefix"
                )));
            }
            for existing in exts.iter() {
                for existing_prefix in existing.table_prefixes() {
                    if prefix_overlaps(prefix, existing_prefix) {
                        return Err(AxilError::plugin(format!(
                            "extension `{id}` table prefix `{prefix}` overlaps with existing \
                             extension `{}` prefix `{existing_prefix}`",
                            existing.id(),
                        )));
                    }
                }
            }
        }
        exts.push(ext);
        Ok(())
    }

    fn insert_record(&self, record: Record) -> Result<Record> {
        self.insert_record_inner(record).map(|(record, _superseded)| record)
    }

    /// Insert a record and report how many existing records it superseded.
    ///
    /// Identical to [`Axil::insert_record`], but returns the auto-supersede
    /// count alongside the stored record so callers that need to account for
    /// side effects (notably [`crate::portable`] import, which must surface how
    /// many local records an import demoted) can see it. Normal inserts discard
    /// the count via the [`Axil::insert_record`] wrapper.
    fn insert_record_inner(&self, mut record: Record) -> Result<(Record, usize)> {
        let table = record.table.clone();
        let _span = crate::otel::span("axil.insert", &[("table", table.clone())]);
        let timer = self.metrics.start_timer(OpType::Insert);
        let mut superseded_count = 0usize;
        // Auto-score importance if not already set.
        if record.data.get("_importance").is_none() && !table.starts_with('_') {
            let score = crate::importance::compute_importance(&record.data);
            if let Some(obj) = record.data.as_object_mut() {
                obj.insert("_importance".to_string(), serde_json::json!(score));
            }
        }
        if !table.starts_with('_') {
            let has_consent = record
                .metadata
                .as_ref()
                .and_then(|m| m.get("consent"))
                .is_some();
            if !has_consent {
                let _ = self.apply_consent_defaults(&mut record);
            }
        }
        self.storage.insert(&record)?;
        self.audit("insert", &record.id, &table);
        #[cfg(feature = "event-log")]
        self.capture_semantic_event("insert", None, &record);
        self.run_insert_hooks(&record)?;

        self.publish_canonical_for_record(&record);

        // Auto-embed and auto-supersede: embed text, then reuse the vector
        // for supersede check to avoid redundant embedding.
        if !table.starts_with('_') && self.has_vector_index() && self.embedder.is_some() {
            let text = crate::util::searchable_text(&record.data);
            if !text.is_empty() && text.len() > 5 {
                if let Ok(vec) = self.require_embedder().and_then(|e| e.embed(&text)) {
                    let indexed = self
                        .require_vector_index()
                        .and_then(|vi| vi.add(record.id.clone(), &vec))
                        .is_ok();
                    // Only supersede if the new record was successfully indexed
                    if indexed {
                        match self.auto_supersede_with_vector(&record, &vec) {
                            Ok(n) => superseded_count = n,
                            Err(e) => {
                                crate::diagln!(
                                    "warning: auto-supersede failed for {}: {e}",
                                    record.id
                                )
                            }
                        }
                    }
                }
            }
        }

        if !table.starts_with('_') {
            self.sync_recall_chunks_for_record(&record)?;
        }

        // Auto-link: if graph is available, extract entities and create edges.
        if !table.starts_with('_') && self.has_graph_index() {
            if let Err(e) = self.auto_link(&record.id, None) {
                crate::diagln!("warning: auto-link failed for {}: {e}", record.id);
            }
        }

        // Sync the code_refs reverse index so callers (CLI, MCP, library)
        // automatically maintain `_idx_code_refs` without per-call hooks.
        // Best-effort: a failure here doesn't roll back the storage write.
        if let Err(e) =
            crate::code_refs::sync_for_record(self, &record, crate::code_refs::SyncMode::Insert)
        {
            crate::diagln!(
                "warning: code_refs index sync failed for {}: {e}",
                record.id
            );
        }

        let elapsed = timer.finish();
        crate::otel::record_operation("insert", &table, elapsed);
        Ok((record, superseded_count))
    }

    /// Whether a record would be auto-embedded into the vector index on insert.
    ///
    /// Mirrors the auto-embed gate in [`Axil::insert_record`] **exactly**
    /// (non-internal table, `searchable_text` non-empty, length > 5). The
    /// reverse-orphan reconciliation in [`Axil::embedding_gap`] /
    /// [`Axil::reembed_missing`] depends on this matching the insert gate, or it
    /// false-positives on records that were never meant to be embedded. Kept next
    /// to the insert path so any drift is immediately visible.
    ///
    /// `pub(crate)` so [`crate::portable`] import can reuse the exact same gate
    /// when deciding which imported records to verify as embedded, rather than
    /// keeping a second copy that could silently drift.
    pub(crate) fn is_embeddable(record: &Record) -> bool {
        if record.table.starts_with('_') {
            return false;
        }
        let text = crate::util::searchable_text(&record.data);
        !text.is_empty() && text.len() > 5
    }

    /// The table-prefix half of the FTS insert gate: non-internal tables only.
    ///
    /// The FTS engine ALSO skips records with no extractable text (see
    /// [`SearchIndex::would_index`]), so reverse-orphan reconciliation must
    /// combine this with `would_index` — otherwise a text-less record (e.g.
    /// `{"n": 5}`) is flagged "missing an FTS document" forever and a re-index
    /// is a phantom no-op.
    fn is_fts_indexable(record: &Record) -> bool {
        !record.table.starts_with('_')
    }

    /// The [`EMBEDDED_TABLES`] entry for a row of an internal table whose
    /// writer embeds it and the text it embeds, as `(table, text)`: `None`
    /// for any other table, or when the row lacks that text (the writer
    /// embedded nothing).
    fn writer_text(record: &Record) -> Option<(&'static EmbeddedTable, String)> {
        let entry = EMBEDDED_TABLES.iter().find(|e| e.table == record.table)?;
        // A code proxy its writer keeps to full text alone: no vector is missing.
        if record.data.get("words_only") == Some(&Value::Bool(true)) {
            return None;
        }
        let field = |name: &str| record.data.get(name).and_then(Value::as_str);
        let text = match entry.text {
            EmbeddedText::Field(name) => field(name)?.to_string(),
            EmbeddedText::Labeled { label, body } => {
                let (label, body) = (field(label)?, field(body)?);
                if body.is_empty() {
                    return None;
                }
                format!("{label}: {body}")
            }
        };
        (!text.is_empty()).then_some((entry, text))
    }

    /// [`Axil::writer_text`] for the tables reconciliation covers (an entry
    /// with `reconciled`), as `(table, text)`.
    fn embedded_internal_text(record: &Record) -> Option<(&'static str, String)> {
        Self::writer_text(record)
            .filter(|(entry, _)| entry.reconciled)
            .map(|(entry, text)| (entry.table, text))
    }

    /// The text `record` is embedded from: a memory record's searchable text
    /// (what insert embeds), or for a row of an internal table whose writer
    /// embeds it, the text that writer embeds ([`EMBEDDED_TABLES`]). `None`
    /// for a record nothing embeds.
    pub fn embedding_text(record: &Record) -> Option<String> {
        if Self::is_embeddable(record) {
            return Some(crate::util::searchable_text(&record.data));
        }
        Self::writer_text(record).map(|(_, text)| text)
    }

    /// Whether `table` has a record that `wanted` accepts and that is there to be
    /// looked up. In a table of the user that is any record. Most internal tables
    /// (`_…`) are logs that no text leads to: of those a row counts when its writer
    /// embeds it, with a vector or not yet, or when it has been given a vector.
    /// One that only the full text has doesn't count.
    pub fn finds_any(&self, table: &str, wanted: impl Fn(&Record) -> bool) -> Result<bool> {
        if !table.starts_with('_') {
            return self.storage.any(table, None, |_| true, wanted);
        }
        let Some(entry) = EMBEDDED_TABLES.iter().find(|entry| entry.table == table) else {
            let Some(vectors) = &self.vector_index else {
                return Ok(false);
            };
            let has_vector = |id: &RecordId| vectors.contains(id);
            return self.storage.any(table, None, has_vector, wanted);
        };
        let key = match entry.text {
            EmbeddedText::Field(key) | EmbeddedText::Labeled { body: key, .. } => key,
        };
        let is_wanted = |record: &Record| Self::writer_text(record).is_some() && wanted(record);
        self.storage.any(table, Some(key), |_| true, is_wanted)
    }

    /// Embed `record` into the default vector index from the text it is
    /// embedded from ([`Axil::embedding_text`]). Writers of internal tables
    /// embed their rows through this, so a rebuild under another model,
    /// which reads the same text, cannot embed a row from other text than its
    /// writer did. Returns `false`, embedding nothing, for a record nothing
    /// embeds; errors as [`Axil::embed_text`] does.
    pub fn embed_row(&self, record: &Record) -> Result<bool> {
        let Some(text) = Self::embedding_text(record) else {
            return Ok(false);
        };
        self.embed_text(&record.id, &text)?;
        Ok(true)
    }

    /// The rows among `records` that [`TABLE_VECTORS_WAITING`] says get a vector
    /// later.
    fn waiting_for_vectors(records: &[Record]) -> std::collections::HashSet<RecordId> {
        let notes = records.iter().filter(|r| r.table == TABLE_VECTORS_WAITING);
        let ids = notes.filter_map(|note| note.data.get("ids")?.as_array());
        let noted: std::collections::HashSet<&str> =
            ids.flatten().filter_map(Value::as_str).collect();
        // A later run may have removed some.
        let rows = records.iter().filter(|r| noted.contains(r.id.as_str()));
        rows.map(|r| r.id.clone()).collect()
    }

    /// Rows that should have a vector embedding but don't.
    ///
    /// Takes an already-scanned record slice so the caller can share one full
    /// scan across reconciliation checks. Empty unless both a vector index and
    /// an embedder are configured — a user who only ever calls `add_vector`
    /// manually (no embedder) must not be flagged as missing embeddings.
    fn embedding_gap(&self, records: &[Record]) -> EmbeddingGap {
        let mut gap = EmbeddingGap::default();
        if !self.has_vector_index() || self.embedder.is_none() {
            return gap;
        }
        let Some(ref vi) = self.vector_index else {
            return gap;
        };
        let waiting = Self::waiting_for_vectors(records);
        gap.waiting = waiting.len();
        // One whose vector is still to come isn't missing it.
        let mut indexed = waiting;
        indexed.extend(vi.all_ids().unwrap_or_default());
        let mut internal: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
        for record in records {
            let missing = usize::from(!indexed.contains(&record.id));
            if Self::is_embeddable(record) {
                gap.missing += missing;
                gap.embeddable += 1;
            } else if let Some((table, _)) = Self::embedded_internal_text(record) {
                let (table_missing, rows) = internal.entry(table).or_default();
                *table_missing += missing;
                *rows += 1;
            }
        }
        gap.internal = internal
            .into_iter()
            .filter(|(_, (missing, _))| *missing > 0)
            .map(|(table, (missing, rows))| (table, missing, rows))
            .collect();
        gap
    }

    /// How bad an embedding gap is. A torn insert here and there is a warning;
    /// past [`EMBEDDING_GAP_ERROR_RATIO`] of memory records, recall is failing
    /// to find a real share of what the agent stored, which is an error.
    fn embedding_gap_severity(missing: usize, embeddable: usize) -> Severity {
        if missing as f64 > embeddable as f64 * EMBEDDING_GAP_ERROR_RATIO {
            Severity::Error
        } else {
            Severity::Warning
        }
    }

    /// How bad a share of orphaned vectors is. Recall fetches a fixed pool of
    /// nearest vectors and drops the orphans only after the fetch, so every
    /// orphan in the pool costs a live record its slot; past
    /// [`ORPHANED_VECTOR_ERROR_RATIO`] of the index that is a real share of
    /// the pool, which is an error.
    fn orphaned_vectors_severity(orphaned: usize, vectors: usize) -> Severity {
        if orphaned as f64 > vectors as f64 * ORPHANED_VECTOR_ERROR_RATIO {
            Severity::Error
        } else {
            Severity::Warning
        }
    }

    /// Count vectors in the default index whose record no longer exists.
    fn count_orphaned_vectors(&self, records: &[Record]) -> usize {
        let Some(ref vi) = self.vector_index else {
            return 0;
        };
        let live: std::collections::HashSet<&RecordId> = records.iter().map(|r| &r.id).collect();
        vi.all_ids()
            .unwrap_or_default()
            .iter()
            .filter(|id| !live.contains(id))
            .count()
    }

    /// Count records that should have an FTS document but don't.
    ///
    /// Takes an already-scanned record slice so the caller can share one full
    /// scan across reconciliation checks. Returns 0 unless an FTS index is
    /// configured.
    fn count_missing_fts(&self, records: &[Record]) -> usize {
        let Some(ref fi) = self.fts_index else {
            return 0;
        };
        let indexed: std::collections::HashSet<RecordId> =
            fi.all_indexed_ids().unwrap_or_default().into_iter().collect();
        records
            .iter()
            .filter(|r| Self::is_fts_indexable(r) && fi.would_index(r) && !indexed.contains(&r.id))
            .count()
    }

    /// Re-embed and re-index records that committed to storage but are missing
    /// their vector embedding and/or FTS document.
    ///
    /// This closes the reverse-orphan gap: [`Axil::insert_record`] commits the
    /// core record first and then fans out to the secondary indexes, swallowing
    /// embed/index failures. A torn insert can therefore leave a stored memory
    /// permanently invisible to recall. `reembed_missing` reconciles the live
    /// records against the vector and FTS indexes and regenerates the missing
    /// entries. Internal tables are left alone; see
    /// [`Axil::reembed_missing_internal`].
    ///
    /// Returns `(embeddings_restored, fts_docs_restored)`. Best-effort per
    /// record — a single failure does not abort the sweep. A no-op (returns
    /// `(0, 0)`) when no embedder/vector index/FTS index is configured.
    pub fn reembed_missing(&self) -> Result<(usize, usize)> {
        let records = self.storage.scan_all_records()?;

        let mut embeddings_restored = 0usize;
        if self.has_vector_index() && self.embedder.is_some() {
            if let Some(ref vi) = self.vector_index {
                let indexed: std::collections::HashSet<RecordId> =
                    vi.all_ids().unwrap_or_default().into_iter().collect();
                for record in &records {
                    if !Self::is_embeddable(record) || indexed.contains(&record.id) {
                        continue;
                    }
                    let text = crate::util::searchable_text(&record.data);
                    if self.embed_text(&record.id, &text).is_ok() {
                        embeddings_restored += 1;
                    }
                }
            }
        }

        let mut fts_restored = 0usize;
        if let Some(ref fi) = self.fts_index {
            let indexed: std::collections::HashSet<RecordId> =
                fi.all_indexed_ids().unwrap_or_default().into_iter().collect();
            for record in &records {
                if !Self::is_fts_indexable(record)
                    || !fi.would_index(record)
                    || indexed.contains(&record.id)
                {
                    continue;
                }
                if fi.on_record_insert(record).is_ok() {
                    fts_restored += 1;
                }
            }
        }

        if embeddings_restored > 0 || fts_restored > 0 {
            self.audit_heal_action(
                "reembed_missing",
                &format!(
                    "restored {embeddings_restored} missing embeddings, {fts_restored} missing FTS docs"
                ),
            );
        }

        Ok((embeddings_restored, fts_restored))
    }

    /// Embed the rows of internal tables whose writers embed them (code
    /// proxies, file / module / project summaries, dep docs, recall chunks,
    /// checkpoints; the reconciled [`EMBEDDED_TABLES`]) that have no vector,
    /// with the text their writer embeds. Returns `(embedded, failed)`: rows
    /// that got a vector, and rows that still have none because embedding
    /// them failed.
    ///
    /// Those writers ignore a failed embed, so rows written while the vector
    /// store was unavailable have none. Restoring them is not automatic:
    /// [`Axil::reembed_missing`], `heal_all`, the end-of-session heal and the
    /// indexer all leave them alone, because restoring them changes rankings
    /// (see [`INTERNAL_EMBED_EFFECT`]). Callers opt in
    /// (`axil heal --embed-internal`). Rows of the code index that wait for
    /// their vector are left to those who make it.
    ///
    /// Rows are embedded in micro-batches with one `.vec` commit each, as
    /// their writers' bulk paths do. A batch that fails is retried row by
    /// row, so only the rows that cannot be embedded count as failed.
    /// A no-op without a vector index and an embedder.
    pub fn reembed_missing_internal(&self) -> Result<(usize, usize)> {
        if !self.has_vector_index() || self.embedder.is_none() {
            return Ok((0, 0));
        }
        let Some(ref vi) = self.vector_index else {
            return Ok((0, 0));
        };
        let records = self.storage.scan_all_records()?;
        let mut indexed = Self::waiting_for_vectors(&records);
        indexed.extend(vi.all_ids().unwrap_or_default());
        let missing: Vec<(&RecordId, String)> = records
            .iter()
            .filter(|r| !indexed.contains(&r.id))
            .filter_map(|r| Self::embedded_internal_text(r).map(|(_, text)| (&r.id, text)))
            .collect();
        let (mut embedded, mut failed) = (0usize, 0usize);
        for batch in missing.chunks(REEMBED_BATCH) {
            let entries: Vec<(&RecordId, &str)> = batch
                .iter()
                .map(|(id, text)| (*id, text.as_str()))
                .collect();
            if self.embed_fields_batch(&entries).is_ok() {
                embedded += batch.len();
                continue;
            }
            for (id, text) in batch {
                if self.embed_text(id, text).is_ok() {
                    embedded += 1;
                } else {
                    failed += 1;
                }
            }
        }
        if embedded + failed > 0 {
            self.audit_heal_action(
                "reembed_missing_internal",
                &format!(
                    "embedded {embedded} internal-table rows that had no vector, {failed} failed"
                ),
            );
        }
        Ok((embedded, failed))
    }

    /// Embed every row that owns a vector into the default vector index with
    /// the attached embedder, as rebuilding the store under another embedding
    /// model needs: every memory record insert embeds (one stored while the
    /// store was unusable included), and every other row in
    /// `previous_owners`, the rows that had a vector in the store being
    /// replaced.
    ///
    /// Each row is embedded from the text its writer embeds: a memory
    /// record's searchable text, the text the writer of an internal table in
    /// [`EMBEDDED_TABLES`] embeds, and the searchable text of any other row.
    /// A row with a vector but no text (a vector its caller supplied) is left
    /// without one and counted as dropped. Internal rows that had no vector
    /// stay without one: giving them one moves rankings (see
    /// [`Axil::reembed_missing_internal`]), and a rebuild should not.
    ///
    /// Rows are embedded in micro-batches with one `.vec` commit each; a batch
    /// that fails is retried row by row, so only the rows that cannot be
    /// embedded count as failed. `progress` gets `(done, total)` after each
    /// batch. Errors when no vector index or embedder is attached.
    pub fn embed_vector_owners(
        &self,
        previous_owners: &std::collections::HashSet<RecordId>,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<OwnerReembedReport> {
        #[derive(Clone, Copy)]
        enum Kind {
            Memory,
            Internal,
            Other,
        }
        self.require_vector_index()?;
        self.require_embedder()?;
        let records = self.storage.scan_all_records()?;
        let mut report = OwnerReembedReport::default();
        let mut work: Vec<(&RecordId, String, Kind)> = Vec::new();
        for record in &records {
            if Self::is_embeddable(record) {
                let text = crate::util::searchable_text(&record.data);
                work.push((&record.id, text, Kind::Memory));
            } else if !previous_owners.contains(&record.id) {
                continue;
            } else if let Some((_, text)) = Self::writer_text(record) {
                work.push((&record.id, text, Kind::Internal));
            } else {
                let text = crate::util::searchable_text(&record.data);
                if text.is_empty() {
                    report.dropped += 1;
                } else {
                    work.push((&record.id, text, Kind::Other));
                }
            }
        }

        let total = work.len();
        let mut done = 0usize;
        for batch in work.chunks(REEMBED_BATCH) {
            let entries: Vec<(&RecordId, &str)> = batch
                .iter()
                .map(|(id, text, _)| (*id, text.as_str()))
                .collect();
            let embedded: Vec<Kind> = if self.embed_fields_batch(&entries).is_ok() {
                batch.iter().map(|(_, _, kind)| *kind).collect()
            } else {
                let mut embedded = Vec::new();
                for (id, text, kind) in batch {
                    match self.embed_text(id, text) {
                        Ok(()) => embedded.push(*kind),
                        Err(e) => {
                            report.failed += 1;
                            report.first_error.get_or_insert_with(|| e.to_string());
                        }
                    }
                }
                embedded
            };
            for kind in embedded {
                match kind {
                    Kind::Memory => report.memory += 1,
                    Kind::Internal => report.internal += 1,
                    Kind::Other => report.other += 1,
                }
            }
            done += batch.len();
            progress(done, total);
        }

        if total > 0 {
            self.audit_heal_action(
                "embed_vector_owners",
                &format!(
                    "embedded {} memory records, {} internal-table rows and {} other rows; \
                     {} failed, {} dropped for want of text",
                    report.memory, report.internal, report.other, report.failed, report.dropped
                ),
            );
        }
        Ok(report)
    }

    /// Split every record's text into recall units again, with the current
    /// [`crate::util::recall_units`], replacing the units (and their
    /// vectors and FTS documents) written when it was stored. Returns how
    /// many records were re-split.
    ///
    /// Insert splits a record once, so a database written before the
    /// splitter changed keeps the old units until this runs. Records with no
    /// units before or after are left untouched. A no-op without a vector
    /// or FTS index.
    pub fn rebuild_recall_units(&self) -> Result<usize> {
        if !self.has_vector_index() && !self.has_fts_index() {
            return Ok(0);
        }
        let records: Vec<Record> = self
            .storage
            .scan_all_records()?
            .into_iter()
            .filter(|r| !r.table.starts_with('_'))
            .filter(|r| {
                !recall_chunk_ids(r).is_empty()
                    || crate::util::recall_units(&crate::util::searchable_text(&r.data)).len() > 1
            })
            .collect();
        for batch in records.chunks(REEMBED_BATCH) {
            self.batch_sync_recall_chunks(batch)?;
        }
        if !records.is_empty() {
            self.audit_heal_action(
                "rebuild_recall_units",
                &format!("re-split {} records into recall units", records.len()),
            );
        }
        Ok(records.len())
    }

    /// Insert a new record into the given table.
    ///
    /// The record is always committed to storage first. Engine hooks run
    /// after the commit. Generic plugin failures are swallowed (storage is
    /// authoritative), but **vector and timeseries index failures are
    /// propagated** so the caller can detect indexing issues (e.g. missing
    /// embeddings or timeseries capacity exceeded).
    ///
    /// On hook failure the record IS persisted — the error signals that the
    /// secondary index was not updated, not that the insert was rolled back.
    pub fn insert(&self, table: &str, data: Value) -> Result<Record> {
        self.insert_record(Record::new(table, data))
    }

    /// Insert a new record with an explicit creation timestamp.
    ///
    /// Useful for imported histories and benchmark corpora where chronological
    /// ranking should follow source timestamps rather than ingest time.
    pub fn insert_at(
        &self,
        table: &str,
        data: Value,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Record> {
        let mut record = Record::new(table, data);
        record.created_at = created_at;
        record.updated_at = created_at;
        self.insert_record(record)
    }

    /// Insert a fully-formed record, preserving its id, timestamps, and metadata.
    ///
    /// Routes through the same internal insert path as [`Axil::insert`], so every
    /// engine still fires (embedding, FTS, graph auto-link, `code_refs` sync).
    /// Used by [`crate::portable`] import so record ids survive the round trip:
    /// checkpoint `references[]` and `code_refs` point at ids, and remapping them
    /// would break those pointers. If a record with the same id already exists it
    /// is overwritten (upsert), matching the storage layer's id-keyed semantics.
    pub fn insert_preserving(&self, record: Record) -> Result<Record> {
        self.insert_record(record)
    }

    /// Like [`Axil::insert_preserving`], but also returns how many existing
    /// records the insert auto-superseded.
    ///
    /// Used by [`crate::portable`] import so the `ImportReport` can honestly
    /// surface how many local records an import demoted (auto-supersede fires
    /// on the import path just as it does on a normal insert). The recency
    /// guard in [`Axil::auto_supersede_with_vector`] means an import that
    /// preserves an *older* `created_at` never supersedes a fresher local
    /// record, so a non-zero count here always reflects a genuine, newer
    /// incoming record replacing an older near-duplicate.
    pub(crate) fn insert_preserving_counted(&self, record: Record) -> Result<(Record, usize)> {
        self.insert_record_inner(record)
    }

    /// Insert multiple records in a single transaction.
    ///
    /// Much faster than calling `insert()` in a loop because all records share
    /// one storage transaction. Vector embedding is micro-batched and indexed
    /// through a single `add_batch` per micro-batch (one `.vec` commit), and
    /// FTS indexing is batched too — so the whole batch costs a handful of
    /// fsyncs rather than one per record.
    pub fn insert_batch(&self, table: &str, data_items: Vec<Value>) -> Result<Vec<Record>> {
        let timer = self.metrics.start_timer(OpType::Insert);
        let skip_internal = !table.starts_with('_');
        let records: Vec<Record> = data_items
            .into_iter()
            .map(|mut data| {
                if skip_internal && data.get("_importance").is_none() {
                    let score = crate::importance::compute_importance(&data);
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert("_importance".to_string(), serde_json::json!(score));
                    }
                }
                Record::new(table, data)
            })
            .collect();

        self.insert_batch_records(records, skip_internal, timer)
    }

    /// Insert multiple records with explicit creation timestamps.
    ///
    /// Each `(data, created_at)` pair produces one record whose timestamps
    /// are set to the provided value instead of "now".
    pub fn insert_batch_at(
        &self,
        table: &str,
        items: Vec<(Value, chrono::DateTime<chrono::Utc>)>,
    ) -> Result<Vec<Record>> {
        let timer = self.metrics.start_timer(OpType::Insert);
        let skip_internal = !table.starts_with('_');
        let records: Vec<Record> = items
            .into_iter()
            .map(|(mut data, ts)| {
                if skip_internal && data.get("_importance").is_none() {
                    let score = crate::importance::compute_importance(&data);
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert("_importance".to_string(), serde_json::json!(score));
                    }
                }
                let mut record = Record::new(table, data);
                record.created_at = ts;
                record.updated_at = ts;
                record
            })
            .collect();

        self.insert_batch_records(records, skip_internal, timer)
    }

    /// Bulk insert optimized for historical/imported data.
    ///
    /// Skips recall-chunk creation and auto-link, keeping only storage +
    /// batch embedding + FTS indexing. Use this when ingesting large
    /// corpora where per-record chunking would dominate runtime.
    /// Callers can run `sync_recall_chunks` on individual records later
    /// if chunked recall is needed.
    pub fn insert_batch_raw(
        &self,
        table: &str,
        items: Vec<(Value, chrono::DateTime<chrono::Utc>)>,
    ) -> Result<Vec<Record>> {
        let timer = self.metrics.start_timer(OpType::Insert);
        let skip_internal = !table.starts_with('_');
        let records: Vec<Record> = items
            .into_iter()
            .map(|(mut data, ts)| {
                if skip_internal && data.get("_importance").is_none() {
                    let score = crate::importance::compute_importance(&data);
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert("_importance".to_string(), serde_json::json!(score));
                    }
                }
                let mut record = Record::new(table, data);
                record.created_at = ts;
                record.updated_at = ts;
                record
            })
            .collect();

        self.storage.insert_batch(&records)?;

        let has_embedder = self.has_vector_index() && self.embedder.is_some();

        // Batch embed all records.
        if skip_internal && has_embedder {
            const MICRO_BATCH: usize = 32;
            let texts: Vec<String> = records
                .iter()
                .map(|r| crate::util::searchable_text(&r.data))
                .collect();
            let embeddable: Vec<(usize, &str)> = texts
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.is_empty() && t.len() > 5)
                .map(|(i, t)| (i, t.as_str()))
                .collect();

            if !embeddable.is_empty() {
                if let (Ok(embedder), Ok(vi)) =
                    (self.require_embedder(), self.require_vector_index())
                {
                    for chunk in embeddable.chunks(MICRO_BATCH) {
                        let batch_texts: Vec<&str> = chunk.iter().map(|(_, t)| *t).collect();
                        let vectors = embedder.embed_batch(&batch_texts).or_else(|_| {
                            batch_texts
                                .iter()
                                .map(|t| embedder.embed(t))
                                .collect::<Result<Vec<_>>>()
                        });
                        if let Ok(vecs) = vectors {
                            let batch: Vec<(RecordId, &[f32])> = chunk
                                .iter()
                                .enumerate()
                                .filter(|(vec_idx, _)| *vec_idx < vecs.len())
                                .map(|(vec_idx, &(rec_idx, _))| {
                                    (records[rec_idx].id.clone(), vecs[vec_idx].as_slice())
                                })
                                .collect();
                            let _ = vi.add_batch(&batch);
                        }
                    }
                }
            }
        }

        // Audit only — no recall chunks in raw batch mode.
        // Callers index FTS fields explicitly as needed.
        for record in &records {
            self.audit("insert", &record.id, table);
        }

        timer.finish();
        Ok(records)
    }

    /// Shared implementation for batch insert variants.
    ///
    /// Uses batch embedding (single ONNX call) instead of per-record embed
    /// for 5-10x faster vector indexing on bulk ingestion.
    fn insert_batch_records(
        &self,
        mut records: Vec<Record>,
        skip_internal: bool,
        timer: crate::metrics::Timer,
    ) -> Result<Vec<Record>> {
        // Per-table consent defaults must apply to batch writes too —
        // without this, bulk imports read back as implicit `private`
        // regardless of `axil consent default`, breaking cross-project
        // recall for bulk-ingested records.
        if skip_internal {
            for record in records.iter_mut() {
                let has_consent = record
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("consent"))
                    .is_some();
                if !has_consent {
                    let _ = self.apply_consent_defaults(record);
                }
            }
        }
        self.storage.insert_batch(&records)?;

        let has_embedder = self.has_vector_index() && self.embedder.is_some();
        let has_graph = self.has_graph_index();

        // Batch embed: collect all texts, run micro-batched ONNX inference, then index.
        // Micro-batching (8 texts per call) avoids the quadratic padding cost of
        // one giant batch while still amortising the ONNX session lock overhead.
        if skip_internal && has_embedder {
            const MICRO_BATCH: usize = 32;

            let texts: Vec<String> = records
                .iter()
                .map(|r| crate::util::searchable_text(&r.data))
                .collect();
            let embeddable: Vec<(usize, &str)> = texts
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.is_empty() && t.len() > 5)
                .map(|(i, t)| (i, t.as_str()))
                .collect();

            if !embeddable.is_empty() {
                if let (Ok(embedder), Ok(vi)) =
                    (self.require_embedder(), self.require_vector_index())
                {
                    for chunk in embeddable.chunks(MICRO_BATCH) {
                        let batch_texts: Vec<&str> = chunk.iter().map(|(_, t)| *t).collect();
                        let vectors = embedder.embed_batch(&batch_texts).or_else(|_| {
                            batch_texts
                                .iter()
                                .map(|t| embedder.embed(t))
                                .collect::<Result<Vec<_>>>()
                        });
                        if let Ok(vecs) = vectors {
                            let batch: Vec<(RecordId, &[f32])> = chunk
                                .iter()
                                .enumerate()
                                .filter(|(vec_idx, _)| *vec_idx < vecs.len())
                                .map(|(vec_idx, &(rec_idx, _))| {
                                    (records[rec_idx].id.clone(), vecs[vec_idx].as_slice())
                                })
                                .collect();
                            let _ = vi.add_batch(&batch);
                        }
                    }
                }
            }
        }

        for record in &records {
            self.audit("insert", &record.id, &record.table);
            // Skip run_insert_hooks — batch embedding above already indexed
            // vectors. Timeseries runs in this loop; FTS is batched below.
            // Running hooks here would double-embed every record through
            // VectorEngine::on_record_insert.
            if !record.table.starts_with('_') {
                for plugin in &self.plugins {
                    let _ = plugin.on_record_insert(record);
                }
                if let Some(ref tsi) = self.timeseries_index {
                    let _ = tsi.on_record_insert(record);
                }
            }
        }

        // FTS: index the whole batch through one commit (see
        // `SearchIndex::index_records_batch`) rather than one per record.
        if skip_internal {
            if let Some(ref fi) = self.fts_index {
                let _ = fi.index_records_batch(&records);
            }
        }

        if skip_internal {
            // Sync recall chunks for all records in one pass — flattens chunks
            // across the whole batch, embeds them through a single micro-batched
            // loop, then fans out. Avoids the quadratic cost of the previous
            // per-record path which called `embed_batch` once per record and
            // paid the ONNX session-mutex latency N times.
            let _ = self.batch_sync_recall_chunks(&records);

            if has_graph {
                for record in &records {
                    if let Err(e) = self.auto_link(&record.id, None) {
                        crate::diagln!("warning: auto-link failed for {}: {e}", record.id);
                    }
                }
            }
        }

        timer.finish();
        Ok(records)
    }

    /// Run all plugin insert hooks for a record after storage commit.
    ///
    /// Generic plugin failures are swallowed (storage is authoritative), but
    /// vector, timeseries, and FTS index failures are propagated so callers
    /// can detect indexing issues.
    fn run_insert_hooks(&self, record: &Record) -> Result<()> {
        let internal = record.table.starts_with('_');

        // Generic plugins, the vector index and the FTS index hold
        // user-facing content only — internal tables must not pollute
        // semantic or full-text search results.
        if !internal {
            for plugin in &self.plugins {
                let _ = plugin.on_record_insert(record);
            }
            if let Some(ref vi) = self.vector_index {
                vi.on_record_insert(record)?;
            }
            if let Some(ref fi) = self.fts_index {
                fi.on_record_insert(record)?;
            }
        }

        // The timeseries index is a time index, not a search index:
        // `_summaries` rows (created by `downsample`) are themselves
        // time-series data and must be reachable via since()/timeline().
        // Other internal tables stay out to avoid time-query noise.
        if !internal || record.table == "_summaries" {
            if let Some(ref tsi) = self.timeseries_index {
                tsi.on_record_insert(record)?;
            }
        }
        Ok(())
    }

    /// Get a record by ID.
    pub fn get(&self, id: &RecordId) -> Result<Option<Record>> {
        let timer = self.metrics.start_timer(OpType::Get);
        let result = self.storage.get(id);
        let elapsed = timer.finish();
        crate::otel::record_operation("get", "", elapsed);
        result
    }

    /// Get a record by ID and bump its activation level.
    ///
    /// This is the preferred method for agent recall paths where access
    /// frequency should influence future ranking. The activation bump is
    /// lazy (applied on read, not via background process).
    pub fn get_and_activate(
        &self,
        id: &RecordId,
        config: &crate::activation::ActivationConfig,
    ) -> Result<Option<Record>> {
        let record = self.get(id)?;
        if let Some(ref r) = record {
            self.bump_activation(r, config)?;
        }
        Ok(record)
    }

    /// Bump a record's activation level and update `_last_accessed`.
    ///
    /// This writes the updated activation back to storage. The decay is
    /// computed lazily at read time, so only the raw activation value is stored.
    pub fn bump_activation(
        &self,
        record: &Record,
        config: &crate::activation::ActivationConfig,
    ) -> Result<()> {
        let now = chrono::Utc::now();
        let (new_activation, timestamp) = crate::activation::compute_bump(record, &now, config);

        let mut data = record.data.clone();
        if let Some(obj) = data.as_object_mut() {
            obj.insert("_activation".to_string(), serde_json::json!(new_activation));
            obj.insert("_last_accessed".to_string(), serde_json::json!(timestamp));
        }
        self.storage.update(&record.id, data)?;
        Ok(())
    }

    /// Delete a record by ID.
    ///
    /// Engine hooks run after the storage write commits. See `insert` for
    /// the rationale on swallowing plugin errors.
    ///
    /// When the default vector store exists on disk but this handle has no
    /// vector index attached, the delete commits a note of the id with it,
    /// and the next handle that attaches the store removes the vector.
    pub fn delete(&self, id: &RecordId) -> Result<bool> {
        let _span = crate::otel::span("axil.delete", &[]);
        let timer = self.metrics.start_timer(OpType::Delete);

        // Capture the record before deleting for audit trail and companion cleanup.
        let existing_record = self.storage.get(id)?;
        let table_name = existing_record
            .as_ref()
            .map(|r| r.table.clone())
            .unwrap_or_default();

        let deleted = self
            .storage
            .delete_noting_vector(id, self.vector_store_detached)?;

        if deleted {
            if table_name != RECALL_CHUNKS_TABLE {
                if let Some(ref record) = existing_record {
                    self.delete_recall_chunks_for_source(record)?;
                }
            }
            for plugin in &self.plugins {
                if let Err(_e) = plugin.on_record_delete(id) {
                    // Storage already committed — same rationale as insert.
                }
            }

            if let Some(ref vi) = self.vector_index {
                vi.on_record_delete(id)?;
            }

            self.delete_from_vector_spaces(std::slice::from_ref(id));

            // Cascade-delete graph edges referencing this record.
            if let Some(ref gi) = self.graph_index {
                gi.on_record_delete(id)?;
            }

            // Remove from time index.
            if let Some(ref tsi) = self.timeseries_index {
                tsi.on_record_delete(id)?;
            }

            if let Some(ref fi) = self.fts_index {
                fi.on_record_delete(id)?;
            }

            // Drop reverse-index rows pointing at the deleted record so
            // related-memory recall doesn't surface a tombstone.
            if !table_name.starts_with('_') {
                if let Err(e) = crate::code_refs::drop_for_record(self, id) {
                    crate::diagln!("warning: code_refs index cleanup failed for {id}: {e}");
                }
            }

            // Doubt beliefs sourced from deleted entity facts.
            if table_name == "_entities" {
                // Only beliefs naming THIS entity lose standing — deleting one
                // entity fact must never touch unrelated beliefs.
                let deleted_name = existing_record
                    .as_ref()
                    .and_then(|r| r.data.get("entity"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                if let Some(deleted_name) = deleted_name {
                    if let Ok(beliefs) = self.storage.list("_beliefs", usize::MAX, 0) {
                        let deleted_id_str = id.to_string();
                        for belief in &beliefs {
                            // Beliefs auto-generated from entities carry the
                            // source entity's name in `entity`.
                            let belief_entity =
                                belief.data.get("entity").and_then(|v| v.as_str());
                            if belief_entity != Some(deleted_name.as_str()) {
                                continue;
                            }
                            let already_doubted = belief
                                .data
                                .get("doubted")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let is_consolidated =
                                belief.data.get("source").and_then(|v| v.as_str())
                                    == Some("consolidated");
                            if is_consolidated && !already_doubted {
                                let mut data = belief.data.clone();
                                if let Some(obj) = data.as_object_mut() {
                                    obj.insert("doubted".to_string(), serde_json::json!(true));
                                    obj.insert(
                                        "confidence".to_string(),
                                        serde_json::json!(0.3),
                                    );
                                    obj.insert(
                                        "_doubt_reason".to_string(),
                                        serde_json::json!(format!(
                                            "source entity fact {deleted_id_str} deleted"
                                        )),
                                    );
                                }
                                // Through `update`, not raw storage, so the
                                // revision reaches the event log.
                                let _ = self.update(&belief.id, data);
                            }
                        }
                    }
                }
            }

            self.audit("delete", id, &table_name);
        }

        let elapsed = timer.finish();
        crate::otel::record_operation("delete", &table_name, elapsed);
        Ok(deleted)
    }

    /// Fan a delete out to the named vector spaces: a vector added via
    /// `add_vector_in` must not outlive its record as an orphan that can
    /// shadow live results in that space. Best-effort: the records are
    /// already gone from storage at this point.
    fn delete_from_vector_spaces(&self, ids: &[RecordId]) {
        let Some(ref factory) = self.vector_space_factory else {
            return;
        };
        let spaces = match factory.space_names(&self.path) {
            Ok(spaces) => spaces,
            Err(e) => {
                crate::diagln!("warning: named-space delete cleanup skipped: {e}");
                return;
            }
        };
        // A space this handle already has open deletes through its live
        // index; any other is cleaned in its durable store without being
        // loaded. The cache read lock is held throughout so no concurrent
        // open can take the file between the check and the direct delete.
        let Ok(cache) = self.vector_space_cache.read() else {
            crate::diagln!(
                "warning: named-space delete cleanup skipped: vector space cache lock poisoned"
            );
            return;
        };
        for space in spaces {
            let result = match (cache.get(&space), ids) {
                (Some(vi), _) => vi.on_records_delete(ids),
                (None, [id]) => factory.remove_from_space(&self.path, &space, id),
                (None, _) => factory.remove_many_from_space(&self.path, &space, ids),
            };
            if let Err(e) = result {
                let which = match ids {
                    [id] => id.to_string(),
                    _ => format!("{} records", ids.len()),
                };
                crate::diagln!("warning: vector space '{space}' cleanup failed for {which}: {e}");
            }
        }
    }

    /// Delete many rows of internal (`_`-prefixed) tables at once: one
    /// storage transaction, and one call to each engine. Ids without a record
    /// are skipped. Returns how many rows were deleted.
    ///
    /// For the upkeep of derived data, where a cleanup can remove tens of
    /// thousands of rows and [`Axil::delete`] would commit to every engine's
    /// file for each. It does what `delete` does for an internal row, edges
    /// included, except that it does not doubt the beliefs drawn from an
    /// entity fact. Like `delete` it leaves internal rows out of the audit
    /// log; see [`Axil::audit_deletes`].
    ///
    /// An id of a record in any other table is an error, and then nothing is
    /// deleted.
    pub fn delete_internal_batch(&self, ids: &[RecordId]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let timer = self.metrics.start_timer(OpType::Delete);
        let rows = self
            .storage
            .delete_many(ids, self.vector_store_detached, true)?;
        if !rows.is_empty() {
            let ids: Vec<RecordId> = rows.iter().map(|(id, _)| id.clone()).collect();
            for plugin in &self.plugins {
                if let Err(_e) = plugin.on_records_delete(&ids) {
                    // Storage already committed — same rationale as insert.
                }
            }
            if let Some(ref vi) = self.vector_index {
                vi.on_records_delete(&ids)?;
            }
            self.delete_from_vector_spaces(&ids);
            if let Some(ref gi) = self.graph_index {
                gi.on_records_delete(&ids)?;
            }
            if let Some(ref tsi) = self.timeseries_index {
                tsi.on_records_delete(&ids)?;
            }
            if let Some(ref fi) = self.fts_index {
                fi.on_records_delete(&ids)?;
            }
        }
        timer.finish();
        Ok(rows.len())
    }

    /// Store rows of internal (`_`-prefixed) tables, each in place of the one
    /// with the same id if there is one: one storage transaction, and one call
    /// to each engine.
    ///
    /// For derived data that is made anew but should keep what others attached
    /// to it. It leaves everything as deleting the old row and inserting the
    /// new one would, but for the edges, which a delete takes with it. So the
    /// engines forget the old text and vector, and as after an insert the
    /// caller indexes and embeds the new. ([`Axil::update`] would add all text
    /// of an internal row to the full-text index.)
    ///
    /// A row of any other table is an error, and then nothing is stored.
    pub fn replace_internal_batch(&self, rows: &[Record]) -> Result<()> {
        if let Some(row) = rows.iter().find(|row| !row.table.starts_with('_')) {
            return Err(AxilError::InvalidQuery(format!(
                "record {} is in '{}', which is not an internal table",
                row.id, row.table
            )));
        }
        let timer = self.metrics.start_timer(OpType::Insert);
        let replaced = self
            .storage
            .replace_many(rows, self.vector_store_detached)?;
        if !replaced.is_empty() {
            for plugin in &self.plugins {
                if let Err(_e) = plugin.on_records_delete(&replaced) {
                    // Storage already committed — same rationale as insert.
                }
            }
            // The rows are stored, so an engine that is busy is no reason to
            // fail: the old text stays findable until the next time.
            let forget = |engine: &dyn Engine| {
                if let Err(e) = engine.on_records_delete(&replaced) {
                    crate::diagln!(
                        "warning: {} still holds what {} replaced records were: {e}",
                        engine.name(),
                        replaced.len()
                    );
                }
            };
            if let Some(ref vi) = self.vector_index {
                forget(vi.as_ref());
            }
            self.delete_from_vector_spaces(&replaced);
            if let Some(ref tsi) = self.timeseries_index {
                forget(tsi.as_ref());
            }
            if let Some(ref fi) = self.fts_index {
                forget(fi.as_ref());
            }
        }
        timer.finish();
        Ok(())
    }

    /// Update a record's data.
    ///
    /// Engine hooks run after the storage write commits. See `insert` for
    /// the rationale on swallowing generic plugin errors.
    pub fn update(&self, id: &RecordId, data: Value) -> Result<Record> {
        self.update_record(id, data, true)
    }

    /// The body of [`Axil::update`]. `reindex_text = false` skips the
    /// text-derived work (re-embedding, recall-chunk rebuild) for internal
    /// writes that only flip `_`-prefixed bookkeeping fields such as the
    /// supersede markers; every other side effect (engine hooks, audit, event
    /// capture) still runs.
    fn update_record(&self, id: &RecordId, data: Value, reindex_text: bool) -> Result<Record> {
        let timer = self.metrics.start_timer(OpType::Update);
        // The event log classifies transitions, so it needs the pre-write
        // state. Only read it when the log is capturing.
        #[cfg(feature = "event-log")]
        let previous = if self.event_log_enabled() {
            self.storage.get(id).ok().flatten()
        } else {
            None
        };
        let record = self.storage.update(id, data)?;
        // Made from its old text, they must not take the place of newer ones.
        self.new_piece_vectors.lock().remove(id);

        // The same rows as in `run_insert_hooks`: what an insert keeps out of
        // an engine must not get there with the first change.
        let internal = record.table.starts_with('_');
        if !internal {
            for plugin in &self.plugins {
                if let Err(_e) = plugin.on_record_update(&record) {
                    // Storage already committed — same rationale as insert.
                }
            }
        }

        if !internal || record.table == "_summaries" {
            if let Some(ref tsi) = self.timeseries_index {
                tsi.on_record_update(&record)?;
            }
        }

        if !internal {
            if let Some(ref fi) = self.fts_index {
                fi.on_record_update(&record)?;
            }
        }

        // Auto re-embed: if text changed and embedder is available, update the vector.
        if reindex_text
            && !record.table.starts_with('_')
            && self.has_vector_index()
            && self.embedder.is_some()
        {
            let text = crate::util::searchable_text(&record.data);
            if !text.is_empty() && text.len() > 5 {
                let _ = self.embed_text(id, &text);
            }
        }

        if reindex_text && !record.table.starts_with('_') {
            self.sync_recall_chunks_for_record(&record)?;
        }

        if let Err(e) =
            crate::code_refs::sync_for_record(self, &record, crate::code_refs::SyncMode::Update)
        {
            crate::diagln!(
                "warning: code_refs index sync failed for {}: {e}",
                record.id
            );
        }

        self.audit("update", id, &record.table);
        #[cfg(feature = "event-log")]
        self.capture_semantic_event("update", previous.as_ref(), &record);
        timer.finish();
        Ok(record)
    }

    /// List records in a table.
    pub fn list(&self, table: &str) -> Result<Vec<Record>> {
        self.storage.list(table, usize::MAX, 0)
    }

    /// List records from a table with a limit (avoids loading entire table).
    pub fn list_with_limit(&self, table: &str, limit: usize) -> Result<Vec<Record>> {
        self.storage.list(table, limit, 0)
    }

    /// Start building a query.
    pub fn query(&self) -> crate::query::QueryBuilder<'_> {
        let mut qb = crate::query::QueryBuilder::new(
            &self.storage,
            self.vector_index.as_ref().map(|a| a.as_ref()),
            self.embedder.as_ref().map(|a| a.as_ref()),
        );
        if let Some(ref gi) = self.graph_index {
            qb = qb.with_graph(gi.as_ref());
        }
        if let Some(ref tsi) = self.timeseries_index {
            qb = qb.with_timeseries(tsi.as_ref());
        }
        if let Some(ref fi) = self.fts_index {
            qb = qb.with_fts(fi.as_ref());
        }
        qb
    }

    /// List all table names.
    pub fn tables(&self) -> Result<Vec<String>> {
        self.storage.tables()
    }

    /// Total number of records.
    pub fn total_records(&self) -> Result<usize> {
        self.storage.total_records()
    }

    /// Count records in a specific table.
    pub fn count(&self, table: &str) -> Result<usize> {
        self.storage.count(table)
    }

    /// List all table names with their record counts (single transaction).
    pub fn tables_with_counts(&self) -> Result<Vec<(String, usize)>> {
        self.storage.tables_with_counts()
    }

    // ── Vector API ──────────────────────────────────────────────────

    fn require_vector_index(&self) -> Result<&dyn VectorIndex> {
        self.vector_index
            .as_ref()
            .map(|arc| arc.as_ref())
            .ok_or_else(|| self.vectors_unavailable("no vector index configured"))
    }

    fn require_embedder(&self) -> Result<&dyn TextEmbedder> {
        self.embedder
            .as_ref()
            .map(|arc| arc.as_ref())
            .ok_or_else(|| self.vectors_unavailable("no embedder configured — use with_embedder()"))
    }

    /// The error for an operation that needs the default vector index or the
    /// embedder when the handle has none: why the adapter left the vector
    /// engine off, with its fix, when it recorded that (a store holding
    /// another embedding model's vectors, an unreadable one), else `missing`.
    fn vectors_unavailable(&self, missing: &str) -> AxilError {
        match self.degraded_engines.iter().find(|d| d.engine == "vector") {
            Some(d) => AxilError::plugin(format!("{}. Fix: {}", d.summary(), d.fix)),
            None => AxilError::plugin(missing.to_string()),
        }
    }

    /// Embed a record field and store the resulting vector.
    ///
    /// Extracts the text value of the given field from the record's JSON data,
    /// embeds it using the configured model, and stores the vector in the index.
    pub fn embed_field(&self, id: &RecordId, field: &str) -> Result<()> {
        let _span = crate::otel::span("axil.embed", &[("field", field.to_string())]);
        let vi = self.require_vector_index()?;
        let embedder = self.require_embedder()?;

        let record = self
            .storage
            .get(id)?
            .ok_or_else(|| AxilError::NotFound(format!("record {id}")))?;

        let text = record
            .data
            .get(field)
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                AxilError::InvalidQuery(format!("field '{field}' not found or not a string"))
            })?;

        let vector = embedder.embed(text)?;
        vi.add(id.clone(), &vector)?;
        Ok(())
    }

    /// Embed many `(record, text)` pairs and store the vectors in one pass.
    ///
    /// Micro-batches the ONNX inference and indexes every vector through a
    /// single `add_batch` per micro-batch (one `.vec` commit), so ingesting N
    /// chunks costs a handful of fsyncs instead of one per chunk. Callers that
    /// already hold the text (e.g. dep-docs chunk ingest) should prefer this
    /// over a loop of [`Axil::embed_text`]. Records are assumed to exist —
    /// pass ids of records that are stored, or are about to be. A no-op when
    /// no vector index or embedder is configured.
    pub fn embed_fields_batch(&self, entries: &[(&RecordId, &str)]) -> Result<()> {
        if entries.is_empty() || !self.has_vector_index() || self.embedder.is_none() {
            return Ok(());
        }
        let embedder = self.require_embedder()?;
        let vi = self.require_vector_index()?;

        const MICRO_BATCH: usize = 32;
        for chunk in entries.chunks(MICRO_BATCH) {
            let texts: Vec<&str> = chunk.iter().map(|(_, t)| *t).collect();
            let vectors = embedder.embed_batch(&texts).or_else(|_| {
                texts
                    .iter()
                    .map(|t| embedder.embed(t))
                    .collect::<Result<Vec<_>>>()
            })?;
            if vectors.len() != chunk.len() {
                return Err(AxilError::plugin(format!(
                    "embedder returned {} vectors for {} texts — refusing to \
                     silently drop the remainder",
                    vectors.len(),
                    chunk.len()
                )));
            }
            let batch: Vec<(RecordId, &[f32])> = chunk
                .iter()
                .zip(&vectors)
                .map(|((id, _), v)| ((*id).clone(), v.as_slice()))
                .collect();
            vi.add_batch(&batch)?;
        }
        Ok(())
    }

    /// Take everything the full-text index holds of these records out of it.
    #[cfg(feature = "indexer")]
    pub(crate) fn remove_texts(&self, ids: &[RecordId]) -> Result<()> {
        match self.fts_index {
            Some(ref fi) => fi.on_records_delete(ids),
            None => Ok(()),
        }
    }

    /// FTS-index the same named field across many records in one commit.
    ///
    /// Thin wrapper over the buffered `index_field_batch` plugin hook — turns N
    /// per-chunk commits into one. A no-op when no FTS index is configured.
    pub fn index_text_batch(&self, field: &str, entries: &[(&RecordId, &str)]) -> Result<()> {
        if entries.is_empty() || !self.has_fts_index() {
            return Ok(());
        }
        self.require_fts_index()?.index_field_batch(field, entries)
    }

    /// Embed arbitrary text and associate the vector with a record.
    ///
    /// Verifies the record exists before persisting the vector.
    pub fn embed_text(&self, id: &RecordId, text: &str) -> Result<()> {
        if self.storage.get(id)?.is_none() {
            return Err(AxilError::NotFound(format!("record {id}")));
        }
        let vi = self.require_vector_index()?;
        let embedder = self.require_embedder()?;
        let vector = embedder.embed(text)?;
        vi.add(id.clone(), &vector)?;
        Ok(())
    }

    /// Embed a search query, with the embedding model's query prompt if it
    /// has one. Use it for a vector to search stored records with; for text
    /// compared with stored text as a peer, use [`Axil::embed_passage`].
    /// Errors if no embedder is configured.
    pub fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        self.require_embedder()?.embed_query(text)
    }

    /// Embed text the way stored records are embedded, without touching any
    /// record (unlike [`Axil::embed_text`], which also stores the vector).
    /// Use it for a vector that will be stored, or to compare a text with
    /// stored ones as equals (duplicates, a cached question). Errors if no
    /// embedder is configured.
    pub fn embed_passage(&self, text: &str) -> Result<Vec<f32>> {
        self.require_embedder()?.embed(text)
    }

    /// Semantic search: embed text as a query and find similar records.
    pub fn similar_to(&self, text: &str, top_k: usize) -> Result<Vec<(Record, f32)>> {
        let embedder = self.require_embedder()?;
        let vector = embedder.embed_query(text)?;
        self.similar_to_vector(&vector, top_k)
    }

    /// Find the stored records closest to a passage: text compared with
    /// stored text as an equal, as duplicate and supersession checks do. Its
    /// scores are on the scale their thresholds were set on, which a query's
    /// ([`Axil::similar_to`]) are not when the model prompts queries.
    pub fn similar_to_passage(&self, text: &str, top_k: usize) -> Result<Vec<(Record, f32)>> {
        let vector = self.embed_passage(text)?;
        self.similar_to_vector(&vector, top_k)
    }

    /// Raw vector search: find records with similar vectors.
    pub fn similar_to_vector(&self, vector: &[f32], top_k: usize) -> Result<Vec<(Record, f32)>> {
        let _span = crate::otel::span(
            "axil.vector_search",
            &[
                ("top_k", top_k.to_string()),
                ("dimensions", vector.len().to_string()),
            ],
        );
        let timer = self.metrics.start_timer(OpType::VectorSearch);
        let vi = self.require_vector_index()?;
        let results = vi.search(vector, top_k)?;
        let records = self.resolve_scored_public(results)?;
        let elapsed = timer.finish();
        crate::otel::record_operation("vector_search", "", elapsed);
        Ok(records)
    }

    /// Add a pre-computed vector for a record.
    ///
    /// Verifies the record exists before persisting the vector to avoid
    /// orphaned index entries.
    pub fn add_vector(&self, id: &RecordId, vector: &[f32]) -> Result<()> {
        if self.storage.get(id)?.is_none() {
            return Err(AxilError::NotFound(format!("record {id}")));
        }
        self.require_vector_index()?.add(id.clone(), vector)
    }

    /// Add many pre-computed vectors in one call, which the vector index
    /// commits together where it can ([`VectorIndex::add_batch`]).
    ///
    /// Unlike [`Axil::add_vector`], it does not look each record up first: it
    /// is for carrying vectors over from another store for records the caller
    /// has just read, as a rebuild of the vector store does.
    pub fn add_vectors(&self, items: &[(RecordId, &[f32])]) -> Result<()> {
        self.require_vector_index()?.add_batch(items)
    }

    /// Check whether a vector index is configured.
    pub fn has_vector_index(&self) -> bool {
        self.vector_index.is_some()
    }

    /// Number of vectors in the default vector index, or `None` when no
    /// vector index is configured. Constant time — unlike [`Axil::info`],
    /// which also stats every companion file on disk.
    pub fn vector_count(&self) -> Option<usize> {
        self.vector_index.as_ref().map(|vi| vi.count())
    }

    /// Fetch a record's stored vector from the default vector index, if present.
    ///
    /// Returns `Ok(None)` when no vector index is configured or the record has
    /// no stored vector. Used by `similar --id` to search with a record's own
    /// fingerprint.
    pub fn get_vector(&self, id: &RecordId) -> Result<Option<Vec<f32>>> {
        match self.vector_index.as_ref() {
            Some(vi) => vi.get_vector(id),
            None => Ok(None),
        }
    }

    // ── Named vector spaces (additive) ──────────────────────────────
    //
    // A named space is an independent HNSW index in a companion file
    // (`<db>.axil.vec.<name>`) with its own stored dimension, so a raw
    // strategy fingerprint never collides with the 384-dim text-embedding
    // index in the default space. These methods are entirely additive: they
    // are the *only* callers of the space factory + cache, and the default
    // vector path ([`Axil::add_vector`] / [`Axil::similar_to_vector`]) is
    // untouched.

    /// Open (or create when `dim` is `Some`) a named vector space, caching the
    /// live index so the companion file is opened at most once per handle.
    fn open_or_create_space(&self, space: &str, dim: Option<usize>) -> Result<Arc<dyn VectorIndex>> {
        validate_space_name(space)?;
        {
            let cache = self
                .vector_space_cache
                .read()
                .map_err(|_| AxilError::plugin("vector space cache lock poisoned"))?;
            if let Some(vi) = cache.get(space) {
                return Ok(vi.clone());
            }
        }
        let factory = self.vector_space_factory.as_ref().ok_or_else(|| {
            AxilError::plugin(
                "no vector-space factory registered — named spaces require the vector engine",
            )
        })?;
        // Hold the write lock across the open so two callers can't both create
        // the same companion file (redb allows one writable handle per file).
        let mut cache = self
            .vector_space_cache
            .write()
            .map_err(|_| AxilError::plugin("vector space cache lock poisoned"))?;
        if let Some(vi) = cache.get(space) {
            return Ok(vi.clone());
        }
        let vi = factory.open_space(&self.path, space, dim)?;
        cache.insert(space.to_string(), vi.clone());
        Ok(vi)
    }

    /// Add a pre-computed vector for a record into a named vector space.
    ///
    /// The space is created lazily on first write, binding the supplied
    /// vector's length as its dimension; later writes with a different length
    /// error with the store's dimension-mismatch message. Verifies the record
    /// exists before persisting to avoid orphaned index entries. Space names
    /// are validated `[a-z0-9_-]{1,32}`.
    pub fn add_vector_in(&self, space: &str, id: &RecordId, vector: &[f32]) -> Result<()> {
        if self.storage.get(id)?.is_none() {
            return Err(AxilError::NotFound(format!("record {id}")));
        }
        let vi = self.open_or_create_space(space, Some(vector.len()))?;
        // Guard the cached-engine path: `open_or_create_space` only validates
        // dimension when it opens the file, so a space already open this session
        // is checked here before we persist a wrong-length vector.
        if vi.dimensions() != vector.len() {
            return Err(AxilError::plugin(format!(
                "dimension mismatch: vector space '{space}' was created with {} dimensions, \
                 but {} supplied",
                vi.dimensions(),
                vector.len()
            )));
        }
        vi.add(id.clone(), vector)
    }

    /// Search a named vector space for records with similar vectors.
    ///
    /// Errors if the space does not exist. Results are resolved to records
    /// directly by id (no recall-core chunk-proxy rewriting), so raw
    /// fingerprints round-trip predictably.
    pub fn similar_in(
        &self,
        space: &str,
        vector: &[f32],
        top_k: usize,
    ) -> Result<Vec<(Record, f32)>> {
        let vi = self.open_or_create_space(space, None)?;
        // Name the space in the error instead of letting the engine's
        // lower-level dimension check fire with less context.
        if vi.dimensions() != vector.len() {
            return Err(AxilError::plugin(format!(
                "dimension mismatch: vector space '{space}' holds {}-dimensional \
                 vectors, but the query has {}",
                vi.dimensions(),
                vector.len()
            )));
        }
        // Over-fetch, then filter: a stale vector whose record is gone must
        // never crowd a live match out of top-k. The window grows until we
        // have enough live hits or the space is exhausted.
        let mut fetch_k = top_k.saturating_mul(3).max(20);
        let mut records = loop {
            let results = vi.search(vector, fetch_k)?;
            let raw_len = results.len();
            let mut live: Vec<(Record, f32)> = Vec::with_capacity(results.len());
            for (id, score) in results {
                if let Some(record) = self.storage.get(&id)? {
                    live.push((record, score));
                }
            }
            if live.len() >= top_k || raw_len < fetch_k || fetch_k >= 4096 {
                break live;
            }
            fetch_k = fetch_k.saturating_mul(4);
        };
        records.truncate(top_k);
        Ok(records)
    }

    /// Fetch a record's stored vector from a named vector space, if present.
    pub fn get_vector_in(&self, space: &str, id: &RecordId) -> Result<Option<Vec<f32>>> {
        let vi = self.open_or_create_space(space, None)?;
        vi.get_vector(id)
    }

    /// List the named vector spaces on disk with each space's dimension and
    /// vector count, sorted by name.
    ///
    /// Returns an empty list when no space factory is registered. Spaces opened
    /// this session answer from the live engine; the rest are probed read-only
    /// via [`VectorSpaceFactory::space_meta`] — no writable handle is taken, so
    /// a listing never contends with concurrent vector writes.
    pub fn vector_spaces(&self) -> Result<Vec<VectorSpaceInfo>> {
        let Some(factory) = self.vector_space_factory.as_ref() else {
            return Ok(Vec::new());
        };
        let names = factory.space_names(&self.path)?;
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let cached = {
                let cache = self
                    .vector_space_cache
                    .read()
                    .map_err(|_| AxilError::plugin("vector space cache lock poisoned"))?;
                cache.get(&name).cloned()
            };
            let (dimensions, count) = match cached {
                Some(vi) => (vi.dimensions(), vi.count()),
                None => factory.space_meta(&self.path, &name)?,
            };
            out.push(VectorSpaceInfo {
                name,
                dimensions,
                count,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Check whether an embedder (text-to-vector) is configured.
    pub fn has_embedder(&self) -> bool {
        self.embedder.is_some()
    }

    /// Whether a stored vector exists for `id` in the vector index.
    ///
    /// Relies on the backend's [`VectorIndex::get_vector`]; a backend without
    /// direct retrieval reports `false`. Auto-embedding on insert is
    /// best-effort (an embedder failure must not lose the record), so a record
    /// can exist without a vector — this is how callers (e.g. import
    /// verification) detect that state instead of discovering it as silently
    /// weaker recall.
    pub fn has_embedding(&self, id: &RecordId) -> bool {
        self.vector_index.as_ref().is_some_and(|vi| vi.contains(id))
    }

    // ── Graph API ───────────────────────────────────────────────────

    fn require_graph_index(&self) -> Result<&dyn GraphIndex> {
        self.graph_index
            .as_ref()
            .map(|arc| arc.as_ref())
            .ok_or_else(|| AxilError::plugin("no graph index configured"))
    }

    /// Create a directed edge between two records.
    ///
    /// Both records must exist. Returns the edge ID.
    pub fn relate(
        &self,
        from: &RecordId,
        edge_type: &str,
        to: &RecordId,
        props: Option<Value>,
    ) -> Result<RecordId> {
        // Verify both endpoints exist.
        if self.storage.get(from)?.is_none() {
            return Err(AxilError::NotFound(format!("source record {from}")));
        }
        if self.storage.get(to)?.is_none() {
            return Err(AxilError::NotFound(format!("target record {to}")));
        }

        let gi = self.require_graph_index()?;
        gi.relate(
            from.clone(),
            edge_type,
            to.clone(),
            props.unwrap_or(Value::Object(Default::default())),
        )
    }

    /// Delete an edge by ID. Returns true if the edge existed.
    pub fn unrelate(&self, edge_id: &RecordId) -> Result<bool> {
        self.require_graph_index()?.unrelate(edge_id)
    }

    /// Get neighbor records reachable from a record.
    pub fn neighbors(
        &self,
        id: &RecordId,
        edge_type: Option<&str>,
        direction: Direction,
    ) -> Result<Vec<Record>> {
        let ids = self
            .require_graph_index()?
            .neighbors(id.clone(), edge_type, direction)?;
        self.resolve_ids(&ids)
    }

    /// Traverse a path from a starting record using path syntax.
    ///
    /// Path syntax: `->edge_type` (outgoing), `<-edge_type` (incoming),
    /// `<->edge_type` (both). Example: `->modified->file`.
    pub fn traverse(&self, start: &RecordId, path: &str) -> Result<Vec<Record>> {
        let steps = crate::plugin::parse_path(path)?;
        self.traverse_steps(start, &steps)
    }

    /// Traverse a path restricted to edges **recorded** at or before
    /// `knowledge_time` — the second temporal axis ("what did the graph look
    /// like as of then?"). Event-time windows (`valid_from`/`valid_until`)
    /// are not filtered here; for the full bi-temporal query use
    /// `GraphEngine::traverse_ids_bitemporal`.
    ///
    /// Walks the trait-level edge lists and filters by `EdgeInfo.created_at`,
    /// so it works with any `GraphIndex` backend without an ABI change.
    pub fn traverse_known_at(
        &self,
        start: &RecordId,
        path: &str,
        knowledge_time: &chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<Record>> {
        let steps = crate::plugin::parse_path(path)?;
        let gi = self.require_graph_index()?;
        let timer = self.metrics.start_timer(OpType::Traversal);

        let mut current: Vec<RecordId> = vec![start.clone()];
        for step in steps {
            let mut next: Vec<RecordId> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for node in &current {
                for edge in gi
                    .edges(node.clone(), Some(&step.edge_type), step.direction)
                    .unwrap_or_default()
                {
                    let known = chrono::DateTime::parse_from_rfc3339(&edge.created_at)
                        .map(|t| t.with_timezone(&chrono::Utc) <= *knowledge_time)
                        .unwrap_or(false);
                    if !known {
                        continue;
                    }
                    // The far side of this edge relative to the node we're on.
                    let neighbor = if edge.from == *node { edge.to } else { edge.from };
                    if seen.insert(neighbor.clone()) {
                        next.push(neighbor);
                    }
                }
            }
            current = next;
            if current.is_empty() {
                break;
            }
        }

        let result = self.resolve_ids(&current);
        let elapsed = timer.finish();
        crate::otel::record_operation("traverse_known_at", "", elapsed);
        result
    }

    /// Traverse using pre-parsed steps.
    pub fn traverse_steps(&self, start: &RecordId, steps: &[TraversalStep]) -> Result<Vec<Record>> {
        let _span = crate::otel::span("axil.traverse", &[("depth", steps.len().to_string())]);
        let timer = self.metrics.start_timer(OpType::Traversal);
        let ids = self.require_graph_index()?.traverse(start.clone(), steps)?;
        let result = self.resolve_ids(&ids);
        let elapsed = timer.finish();
        crate::otel::record_operation("traverse", "", elapsed);
        result
    }

    /// Resolve a list of record IDs into full records, skipping missing ones.
    fn resolve_ids(&self, ids: &[RecordId]) -> Result<Vec<Record>> {
        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(record) = self.storage.get(id)? {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// Check whether a graph index is configured.
    pub fn has_graph_index(&self) -> bool {
        self.graph_index.is_some()
    }

    /// List edges attached to a record in the given direction.
    pub fn edges(
        &self,
        id: &RecordId,
        edge_type: Option<&str>,
        direction: Direction,
    ) -> Result<Vec<EdgeInfo>> {
        self.require_graph_index()?
            .edges(id.clone(), edge_type, direction)
    }

    // ── Time-Series API ─────────────────────────────────────────────

    fn require_timeseries_index(&self) -> Result<&dyn TimeSeriesIndex> {
        self.timeseries_index
            .as_ref()
            .map(|arc| arc.as_ref())
            .ok_or_else(|| AxilError::plugin("no timeseries index configured"))
    }

    /// Get records created within the last `duration_secs` seconds.
    pub fn since(&self, table: Option<&str>, duration_secs: u64) -> Result<Vec<Record>> {
        let ids = self
            .require_timeseries_index()?
            .since(table, duration_secs)?;
        self.resolve_ids(&ids)
    }

    /// Get the most recent `limit` records, ordered newest first.
    pub fn timeline(&self, table: Option<&str>, limit: usize) -> Result<Vec<Record>> {
        let ids = self.require_timeseries_index()?.latest(table, limit)?;
        self.resolve_ids(&ids)
    }

    /// Get records modified within the last `duration_secs` seconds.
    pub fn changed_since(&self, table: Option<&str>, duration_secs: u64) -> Result<Vec<Record>> {
        let ids = self
            .require_timeseries_index()?
            .changed_since(table, duration_secs)?;
        self.resolve_ids(&ids)
    }

    /// Get records in a time range (microseconds since epoch).
    pub fn time_range(
        &self,
        table: Option<&str>,
        start_us: i64,
        end_us: i64,
    ) -> Result<Vec<Record>> {
        let ids = self
            .require_timeseries_index()?
            .range(table, start_us, end_us)?;
        self.resolve_ids(&ids)
    }

    /// Count records grouped by time bucket within a range.
    ///
    /// Returns `(bucket_start_us, count)` pairs sorted chronologically.
    pub fn count_by_bucket(
        &self,
        table: Option<&str>,
        bucket: crate::plugin::TimeBucket,
        start_us: i64,
        end_us: i64,
    ) -> Result<Vec<(i64, usize)>> {
        self.require_timeseries_index()?
            .count_by_bucket(table, bucket, start_us, end_us)
    }

    /// Downsample old records by creating daily summary records and
    /// optionally purging the originals.
    ///
    /// Records older than `retain_days` are grouped by (table, day).
    /// For each group a summary record is inserted into the `_summaries`
    /// table (if it doesn't already exist for that day+table). When
    /// `purge` is true the original records are deleted after summarising.
    ///
    /// Returns `(summaries_created, records_purged)`.
    pub fn downsample(&self, retain_days: u64, purge: bool) -> Result<(usize, usize)> {
        use chrono::Utc;

        const SUMMARIES_TABLE: &str = "_summaries";

        let tsi = self.require_timeseries_index()?;

        let now_us = Utc::now().timestamp_micros();
        let delta_us = i64::try_from(retain_days)
            .ok()
            .and_then(|d| d.checked_mul(86_400_000_000))
            .unwrap_or(i64::MAX);
        let cutoff_us = now_us.saturating_sub(delta_us);

        let old_ids = tsi.range(None, 0, cutoff_us)?;
        if old_ids.is_empty() {
            return Ok((0, 0));
        }

        // Group by (table, day).
        let mut groups: std::collections::BTreeMap<(String, String), Vec<RecordId>> =
            std::collections::BTreeMap::new();
        for id in &old_ids {
            if let Some(record) = self.storage.get(id)? {
                if record.table == SUMMARIES_TABLE {
                    continue;
                }
                // Append-only tables are excluded from downsampling entirely:
                // originals are kept, never summarized-and-purged.
                if self.lifecycle.policy_for(&record.table).compact
                    == crate::config::CompactMode::Never
                {
                    continue;
                }
                let day = record.created_at.format("%Y-%m-%d").to_string();
                groups
                    .entry((record.table.clone(), day))
                    .or_default()
                    .push(id.clone());
            }
        }

        // Load existing summaries once — keyed by (table, day) → (record ID, count).
        // Tracking the count lets us skip records already accounted for.
        let mut existing_summaries: std::collections::HashMap<(String, String), (RecordId, u64)> =
            self.storage
                .list(SUMMARIES_TABLE, usize::MAX, 0)?
                .iter()
                .filter_map(|r| {
                    let t = r.data.get("table")?.as_str()?.to_string();
                    let d = r.data.get("date")?.as_str()?.to_string();
                    let c = r.data.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                    Some(((t, d), (r.id.clone(), c)))
                })
                .collect();

        let mut summaries_created = 0usize;
        let mut records_purged = 0usize;

        for ((table, day), ids) in &groups {
            let key = (table.clone(), day.clone());
            let new_count = ids.len() as u64;

            if let Some((existing_id, old_count)) = existing_summaries.get(&key) {
                // Summary already exists. Compute the correct total:
                // - purge=true: old records were deleted, so ids only contains
                //   NEW records. Total = old_count + new arrivals.
                // - purge=false: old records still exist, so ids contains ALL
                //   records in this bucket. Total = ids.len() (the current truth).
                let correct_count = if purge {
                    old_count + new_count
                } else {
                    new_count
                };
                if correct_count != *old_count {
                    if let Some(existing) = self.storage.get(existing_id)? {
                        let mut new_data = existing.data.clone();
                        new_data["count"] = serde_json::json!(correct_count);
                        self.update(existing_id, new_data)?;
                    }
                    // Update our local cache so subsequent groups see the new count.
                    if let Some(entry) = existing_summaries.get_mut(&key) {
                        entry.1 = correct_count;
                    }
                }
            } else {
                let summary = serde_json::json!({
                    "table": table,
                    "date": day,
                    "count": new_count,
                    "type": "daily_summary",
                });
                let summary_record = self.insert(SUMMARIES_TABLE, summary)?;
                existing_summaries.insert(key, (summary_record.id, new_count));
                summaries_created += 1;
            }

            if purge {
                for id in ids {
                    if self.delete(id)? {
                        records_purged += 1;
                    }
                }
            }
        }

        Ok((summaries_created, records_purged))
    }

    /// Consolidate daily summaries older than `daily_retention_days` into
    /// weekly summaries and optionally purge the consumed daily summaries.
    ///
    /// Weekly summaries are stored in `_summaries` with
    /// `"type": "weekly_summary"` and `"week"` set to the ISO week start date.
    ///
    /// Returns `(weeklies_created, dailies_purged)`.
    pub fn downsample_weekly(
        &self,
        daily_retention_days: u64,
        purge: bool,
    ) -> Result<(usize, usize)> {
        use chrono::{Datelike, Utc};

        const SUMMARIES_TABLE: &str = "_summaries";

        let now = Utc::now();
        // Cap at ~100 years to avoid chrono::Duration::days overflow.
        let days = i64::try_from(daily_retention_days)
            .unwrap_or(i64::MAX)
            .min(36500);
        let cutoff = now - chrono::Duration::days(days);

        // Load all daily summaries.
        let all_summaries = self.storage.list(SUMMARIES_TABLE, usize::MAX, 0)?;

        // Filter to old daily summaries.
        let old_dailies: Vec<_> = all_summaries
            .iter()
            .filter(|r| {
                r.data.get("type").and_then(|v| v.as_str()) == Some("daily_summary")
                    && r.data
                        .get("date")
                        .and_then(|v| v.as_str())
                        .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                        .is_some_and(|date| date <= cutoff.date_naive())
            })
            .collect();

        if old_dailies.is_empty() {
            return Ok((0, 0));
        }

        // Group by (table, week_start_date).
        let mut weekly_groups: std::collections::BTreeMap<(String, String), (u64, Vec<RecordId>)> =
            std::collections::BTreeMap::new();
        for r in &old_dailies {
            let table = match r.data.get("table").and_then(|v| v.as_str()) {
                Some(t) => t.to_string(),
                None => continue,
            };
            let date_str = match r.data.get("date").and_then(|v| v.as_str()) {
                Some(d) => d,
                None => continue,
            };
            let date = match chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
                Ok(d) => d,
                Err(_) => continue,
            };
            let count = r.data.get("count").and_then(|v| v.as_u64()).unwrap_or(0);

            // Compute Monday of the week.
            let weekday = date.weekday().num_days_from_monday();
            let monday = date - chrono::Duration::days(weekday as i64);
            let week_key = monday.format("%Y-%m-%d").to_string();

            let entry = weekly_groups
                .entry((table, week_key))
                .or_insert((0, Vec::new()));
            entry.0 += count;
            entry.1.push(r.id.clone());
        }

        // Check for existing weekly summaries.
        // Map existing weekly summaries: (table, week) → (record_id, count).
        let mut existing_weeklies: std::collections::HashMap<(String, String), (RecordId, u64)> =
            all_summaries
                .iter()
                .filter(|r| r.data.get("type").and_then(|v| v.as_str()) == Some("weekly_summary"))
                .filter_map(|r| {
                    let t = r.data.get("table")?.as_str()?.to_string();
                    let w = r.data.get("week")?.as_str()?.to_string();
                    let c = r.data.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                    Some(((t, w), (r.id.clone(), c)))
                })
                .collect();

        let mut weeklies_created = 0usize;
        let mut dailies_purged = 0usize;

        for ((table, week), (count, daily_ids)) in &weekly_groups {
            let key = (table.clone(), week.clone());
            if let Some((existing_id, old_count)) = existing_weeklies.get(&key) {
                // Weekly already exists. Same logic as downsample():
                // - purge=true: old dailies were deleted, so `count` is from
                //   genuinely new dailies. Total = old + new.
                // - purge=false: old dailies still exist, so `count` is the
                //   sum of ALL dailies in this week. Use it as-is.
                let new_total = if purge { old_count + count } else { *count };
                if new_total != *old_count {
                    if let Some(existing) = self.storage.get(existing_id)? {
                        let mut new_data = existing.data.clone();
                        new_data["count"] = serde_json::json!(new_total);
                        self.update(existing_id, new_data)?;
                    }
                    if let Some(entry) = existing_weeklies.get_mut(&key) {
                        entry.1 = new_total;
                    }
                }
            } else {
                let rec = self.insert(
                    SUMMARIES_TABLE,
                    serde_json::json!({
                        "table": table,
                        "week": week,
                        "count": count,
                        "type": "weekly_summary",
                    }),
                )?;
                existing_weeklies.insert(key, (rec.id, *count));
                weeklies_created += 1;
            }

            if purge {
                for id in daily_ids {
                    if self.delete(id)? {
                        dailies_purged += 1;
                    }
                }
            }
        }

        Ok((weeklies_created, dailies_purged))
    }

    /// Run a full heal cycle using the provided config.
    ///
    /// 1. Downsample old records into daily summaries (purging originals).
    /// 2. Consolidate old daily summaries into weekly summaries (purging dailies).
    ///
    /// Returns a summary of what was done.
    pub fn heal(&self, config: &crate::config::TimeseriesConfig) -> Result<HealReport> {
        let (daily_summaries, records_purged) =
            self.downsample(config.full_retention_days, true)?;
        let (weekly_summaries, dailies_purged) =
            self.downsample_weekly(config.daily_summary_days, true)?;
        Ok(HealReport {
            daily_summaries_created: daily_summaries,
            records_purged,
            weekly_summaries_created: weekly_summaries,
            daily_summaries_purged: dailies_purged,
        })
    }

    /// Check whether a timeseries index is configured.
    pub fn has_timeseries_index(&self) -> bool {
        self.timeseries_index.is_some()
    }

    // ── FTS API ────────────────────────────────────────────────────────

    fn require_fts_index(&self) -> Result<&dyn SearchIndex> {
        self.fts_index
            .as_ref()
            .map(|arc| arc.as_ref())
            .ok_or_else(|| AxilError::plugin("no FTS index configured"))
    }

    /// Manually index a text field for full-text search.
    ///
    /// The record must exist. This is in addition to any auto-indexing
    /// that happens on insert.
    pub fn index_text(&self, id: &RecordId, field: &str, text: &str) -> Result<()> {
        if self.storage.get(id)?.is_none() {
            return Err(AxilError::NotFound(format!("record {id}")));
        }
        self.require_fts_index()?.index_text(id, field, text)
    }

    /// Full-text search across all indexed fields.
    ///
    /// Returns records with their BM25 relevance scores (normalized to `[0, 1)`).
    pub fn search_text(&self, query: &str, limit: usize) -> Result<Vec<(Record, f32)>> {
        let fi = self.require_fts_index()?;
        self.resolve_scored_public(fi.search_text(query, limit)?)
    }

    /// Full-text search scoped to a specific field.
    pub fn search_field(
        &self,
        query: &str,
        field: &str,
        limit: usize,
    ) -> Result<Vec<(Record, f32)>> {
        let fi = self.require_fts_index()?;
        self.resolve_scored_public(fi.search_field(query, field, limit)?)
    }

    /// Full-text search with snippet/highlight generation.
    ///
    /// Returns `(Record, score, snippet_html)` with matched terms in `<b>` tags.
    pub fn search_with_snippets(
        &self,
        query: &str,
        limit: usize,
        max_chars: usize,
    ) -> Result<Vec<(Record, f32, String)>> {
        let fi = self.require_fts_index()?;
        let results = fi.search_with_snippets(query, limit, max_chars)?;
        self.resolve_scored_snippets_public(results)
    }

    /// Fuzzy full-text search with typo tolerance (Levenshtein distance 1-2).
    pub fn search_fuzzy(
        &self,
        query: &str,
        distance: u8,
        limit: usize,
    ) -> Result<Vec<(Record, f32)>> {
        let fi = self.require_fts_index()?;
        self.resolve_scored_public(fi.search_fuzzy(query, distance, limit)?)
    }

    fn resolve_scored_public(
        &self,
        results: Vec<(crate::record::RecordId, f32)>,
    ) -> Result<Vec<(Record, f32)>> {
        let mut best: std::collections::HashMap<RecordId, (Record, f32, usize)> =
            std::collections::HashMap::new();
        for (rank, (rid, score)) in results.into_iter().enumerate() {
            let Some((source_id, record)) = self.resolve_recall_candidate(&rid)? else {
                continue;
            };
            let entry = best
                .entry(source_id.clone())
                .or_insert_with(|| (record, score, rank));
            if score > entry.1 {
                entry.0 = self.storage.get(&source_id)?.unwrap_or(entry.0.clone());
                entry.1 = score;
            }
            entry.2 = entry.2.min(rank);
        }

        let mut values: Vec<(Record, f32, usize)> = best.into_values().collect();
        values.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.2.cmp(&b.2))
        });
        Ok(values
            .into_iter()
            .map(|(record, score, _)| (record, score))
            .collect())
    }

    fn resolve_scored_snippets_public(
        &self,
        results: Vec<(crate::record::RecordId, f32, String)>,
    ) -> Result<Vec<(Record, f32, String)>> {
        let mut best: std::collections::HashMap<RecordId, (Record, f32, String, usize)> =
            std::collections::HashMap::new();
        for (rank, (rid, score, snippet)) in results.into_iter().enumerate() {
            let Some((source_id, record)) = self.resolve_recall_candidate(&rid)? else {
                continue;
            };
            match best.entry(source_id.clone()) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert((record, score, snippet, rank));
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    let entry = entry.get_mut();
                    if score > entry.1 {
                        entry.0 = self.storage.get(&source_id)?.unwrap_or(entry.0.clone());
                        entry.1 = score;
                        entry.2 = snippet;
                    }
                    entry.3 = entry.3.min(rank);
                }
            }
        }

        let mut values: Vec<(Record, f32, String, usize)> = best.into_values().collect();
        values.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.3.cmp(&b.3))
        });
        Ok(values
            .into_iter()
            .map(|(record, score, snippet, _)| (record, score, snippet))
            .collect())
    }

    /// Check whether a FTS index is configured.
    pub fn has_fts_index(&self) -> bool {
        self.fts_index.is_some()
    }

    /// Commit pending FTS writes and optimize the index.
    pub fn fts_optimize(&self) -> Result<()> {
        let fi = self.require_fts_index()?;
        fi.optimize()
    }

    // ── LLM API ─────────────────────────────────────────────

    /// Check whether an LLM provider is configured and available.
    pub fn has_llm(&self) -> bool {
        self.llm_provider.as_ref().is_some_and(|p| p.is_available())
    }

    /// Get the LLM model name, or "none" if no provider is configured.
    pub fn llm_model_name(&self) -> &str {
        self.llm_provider
            .as_ref()
            .map(|p| p.model_name())
            .unwrap_or("none")
    }

    /// Get current session LLM usage statistics.
    pub fn llm_usage(&self) -> crate::llm::LlmUsage {
        self.llm_usage.usage()
    }

    /// Rate-limited, usage-tracked LLM call. All public LLM methods delegate here. All public LLM methods go through here.
    fn llm_call_guarded<F>(&self, f: F) -> Result<crate::llm::LlmResponse>
    where
        F: FnOnce(&dyn crate::llm::LlmProvider) -> Result<crate::llm::LlmResponse>,
    {
        let provider = self
            .llm_provider
            .as_ref()
            .ok_or_else(|| AxilError::plugin("no LLM configured"))?;

        if !provider.is_available() {
            self.llm_usage.record_fallback();
            return Err(AxilError::plugin("LLM provider is not available"));
        }

        let usage = self.llm_usage.usage();
        if !self.llm_rate_limiter.check_and_record(&usage) {
            self.llm_usage.record_fallback();
            return Err(AxilError::plugin(
                "LLM budget/rate limit reached — falling back to algorithmic",
            ));
        }

        let response = f(provider.as_ref())?;
        self.llm_usage
            .record_call(response.input_tokens, response.output_tokens);
        Ok(response)
    }

    /// Call the LLM for text completion, with rate limiting and usage tracking.
    ///
    /// Returns `Err` if no LLM is configured or budget is exceeded —
    /// callers should fall back to algorithmic.
    pub fn llm_complete(&self, prompt: &str) -> Result<crate::llm::LlmResponse> {
        self.llm_call_guarded(|p| p.complete(prompt))
    }

    /// Call the LLM for structured JSON extraction, with rate limiting and usage tracking.
    ///
    /// Returns `Err` if no LLM is configured or budget is exceeded —
    /// callers should fall back to algorithmic.
    pub fn llm_extract_json(
        &self,
        prompt: &str,
        schema_hint: &str,
    ) -> Result<crate::llm::LlmResponse> {
        self.llm_call_guarded(|p| p.extract_json(prompt, schema_hint))
    }

    /// The known names entity extraction uses on insert: the built-in
    /// tools, languages, services and models, plus, when the database sits
    /// in a project's `.axil/` directory, the crates, packages and direct
    /// dependencies that project's manifests declare, plus the names of the
    /// database's `_deps` rows. Built on first use and kept for the life of
    /// the handle, so a dependency added later is known to the next handle.
    pub fn entity_gazetteer(&self) -> &crate::gazetteer::Gazetteer {
        self.entity_gazetteer.get_or_init(|| {
            let mut gazetteer = crate::gazetteer::Gazetteer::builtin();
            if let Some(dir) = project_dir_of(&self.path) {
                gazetteer.load_project_dir(&dir);
            }
            let deps = self
                .storage
                .list(DEPS_TABLE, usize::MAX, 0)
                .unwrap_or_default();
            for row in &deps {
                let name = row.data.get("name").and_then(|v| v.as_str());
                let removed = row.data.get("status").and_then(|v| v.as_str()) == Some("removed");
                if let (Some(name), false) = (name, removed) {
                    gazetteer.add_dependency(name);
                }
            }
            gazetteer
        })
    }

    /// Extract entities using LLM if available, falling back to regex-based extraction.
    ///
    /// LLM extraction produces richer results (person names, concepts) while
    /// regex-based extraction catches code identifiers and file paths.
    /// When both are available, results are merged (LLM wins on conflicts).
    pub fn extract_entities_enhanced(&self, text: &str) -> Vec<crate::entity::Entity> {
        // Always get algorithmic entities as baseline.
        let mut entities = crate::entity::extract_entities_with(text, self.entity_gazetteer());

        // Try LLM enhancement.
        if self.has_llm() {
            let prompt = format!(
                "Extract named entities from this text. Return a JSON array.\n\
                 Text: \"{text}\"\n\
                 Schema: [{{\"name\": \"string\", \"type\": \"person|code|concept|file\"}}]\n\
                 Return ONLY the JSON array, no other text."
            );
            let schema_hint = r#"[{"name": "string", "type": "person|code|concept|file"}]"#;

            if let Ok(response) = self.llm_extract_json(&prompt, schema_hint) {
                if let Ok(llm_entities) =
                    serde_json::from_str::<Vec<serde_json::Value>>(&response.text)
                {
                    let mut seen: std::collections::HashSet<String> =
                        entities.iter().map(|e| e.name.to_lowercase()).collect();

                    for val in llm_entities {
                        if let (Some(name), Some(etype)) = (
                            val.get("name").and_then(|v| v.as_str()),
                            val.get("type").and_then(|v| v.as_str()),
                        ) {
                            let key = name.to_lowercase();
                            if seen.insert(key) {
                                let entity_type = match etype {
                                    "person" => crate::entity::EntityType::Reference,
                                    "file" => crate::entity::EntityType::File,
                                    "code" => crate::entity::EntityType::Code,
                                    _ => crate::entity::EntityType::Reference,
                                };
                                entities.push(crate::entity::Entity {
                                    name: name.to_string(),
                                    entity_type,
                                    source_text: name.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }

        entities
    }

    /// Consolidate facts about an entity using LLM if available,
    /// falling back to template-based merging.
    pub fn consolidate_entity_enhanced(
        &self,
        entity_name: &str,
        facts: &[(String, chrono::DateTime<chrono::Utc>)],
    ) -> String {
        if facts.is_empty() {
            return format!("No known facts about '{entity_name}'.");
        }

        // Try LLM consolidation.
        if self.has_llm() && facts.len() > 1 {
            let facts_text: String = facts
                .iter()
                .enumerate()
                .map(|(i, (text, dt))| format!("{}. '{}' ({})", i + 1, text, dt.format("%Y-%m-%d")))
                .collect::<Vec<_>>()
                .join("\n");

            let prompt = format!(
                "Consolidate these facts about '{entity_name}' into a single brief summary.\n\
                 Facts (newest first):\n{facts_text}\n\n\
                 Write a brief, factual summary noting what changed and when. \
                 Return ONLY the summary text, no other text."
            );

            if let Ok(response) = self.llm_complete(&prompt) {
                let trimmed = response.text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }

        // Algorithmic fallback: template-based merge.
        if facts.len() == 1 {
            return facts[0].0.clone();
        }

        let latest = &facts[0];
        let mut summary = format!("{} (latest: {})", latest.0, latest.1.format("%Y-%m-%d"));
        if facts.len() > 1 {
            summary.push_str(&format!(
                ". {} prior fact{}.",
                facts.len() - 1,
                if facts.len() > 2 { "s" } else { "" }
            ));
        }
        summary
    }

    /// Auto-categorize a record's table using LLM if available.
    ///
    /// Given the record data and existing table names, the LLM suggests
    /// the best table. Returns `None` if no LLM is available or if
    /// the suggestion can't be determined.
    pub fn auto_categorize(&self, data: &Value) -> Option<String> {
        if !self.has_llm() {
            return None;
        }

        let tables = self.tables().ok()?;
        if tables.is_empty() {
            return None;
        }

        let data_str = serde_json::to_string(data).ok()?;
        // Truncate for safety.
        let data_preview = if data_str.len() > 500 {
            &data_str[..500]
        } else {
            &data_str
        };

        let tables_str = tables.join(", ");
        let prompt = format!(
            "Given this data, which table does it belong in? \
             Available tables: [{tables_str}]\n\
             Data: {data_preview}\n\n\
             Return ONLY the table name, nothing else."
        );

        let response = self.llm_complete(&prompt).ok()?;
        let suggestion = response.text.trim().to_lowercase();

        // Only return if it matches an existing table.
        tables
            .iter()
            .find(|t| t.to_lowercase() == suggestion)
            .cloned()
    }

    /// Backfill the timeseries index with all existing records.
    ///
    /// Call this after opening a database with a new timeseries plugin
    /// on a pre-existing database that already has records. Returns the
    /// number of records processed (including re-inserts of already-indexed
    /// records, since `add()` is idempotent).
    ///
    /// Records are processed in batches to avoid loading the entire
    /// database into memory at once.
    pub fn backfill_timeseries(&self) -> Result<usize> {
        let tsi = self.require_timeseries_index()?;
        let tables = self.storage.tables()?;
        let mut count = 0;
        const BATCH_SIZE: usize = 1000;
        for table in &tables {
            let mut offset = 0;
            loop {
                let records = self.storage.list(table, BATCH_SIZE, offset)?;
                if records.is_empty() {
                    break;
                }
                let batch_len = records.len();
                for record in &records {
                    match tsi.on_record_insert(record) {
                        Ok(()) => count += 1,
                        Err(e) => {
                            // Stop on limit errors rather than silently swallowing.
                            return Err(e);
                        }
                    }
                }
                offset += batch_len;
                if batch_len < BATCH_SIZE {
                    break;
                }
            }
        }
        Ok(count)
    }

    // ── Self-Healing API ──────────────────────────────────

    /// Compact the database: purge expired records, superseded records,
    /// and clean orphaned edges/vectors/FTS entries.
    pub fn compact(&self) -> Result<crate::diagnostics::CompactReport> {
        let start = std::time::Instant::now();
        let size_before = self.database_size();

        let mut purged_expired = 0usize;
        let mut purged_superseded = 0usize;

        // 1. Purge expired and superseded records.
        // Uses self.delete() which handles all plugin cascade cleanup.
        // Pinned or high-importance records are protected from compaction.
        let now = chrono::Utc::now();
        let all_ids = self.storage.all_record_ids()?;
        for id in &all_ids {
            if let Some(record) = self.storage.get(id)? {
                // Append-only tables (`[lifecycle.tables.<t>] compact = "never"`)
                // are never purged — audit-log semantics.
                if self.lifecycle.policy_for(&record.table).compact
                    == crate::config::CompactMode::Never
                {
                    continue;
                }
                // Protect high-importance records from compaction
                if crate::importance::is_pinned(&record.data)
                    || crate::importance::get_importance(&record.data) >= 0.8
                {
                    continue;
                }
                if is_expired_record(&record, &now) {
                    self.delete(id)?;
                    purged_expired += 1;
                } else if is_purgeable_superseded(&record) {
                    self.delete(id)?;
                    purged_superseded += 1;
                }
            }
        }

        // 2. Clean orphaned edges, vectors, and FTS entries
        let cleaned_orphaned_edges = self.clean_orphaned_edges();
        let cleaned_orphaned_vectors = self.clean_orphaned_vectors();
        let cleaned_orphaned_fts = self.clean_orphaned_fts();

        let size_after = self.database_size();
        let freed = size_before.saturating_sub(size_after);

        self.audit_heal_action(
            "compact",
            &format!(
                "purged {purged_expired} expired, {purged_superseded} superseded, \
             {cleaned_orphaned_edges} orphaned edges, {cleaned_orphaned_vectors} orphaned vectors, \
             {cleaned_orphaned_fts} orphaned FTS entries"
            ),
        );

        Ok(crate::diagnostics::CompactReport {
            compacted: purged_expired
                + purged_superseded
                + cleaned_orphaned_edges
                + cleaned_orphaned_vectors
                + cleaned_orphaned_fts
                > 0,
            purged_expired,
            purged_superseded,
            cleaned_orphaned_edges,
            cleaned_orphaned_vectors,
            cleaned_orphaned_fts,
            freed_estimate_bytes: freed,
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// The ids of the edges in `graph` with a record at one end that is gone.
    fn orphaned_edges(&self, graph: &dyn GraphIndex) -> Result<Vec<RecordId>> {
        let edges = graph.all_edge_ids()?;
        if edges.is_empty() {
            return Ok(Vec::new());
        }
        // Most records are at the end of many edges, so this reads which there
        // are once, instead of a record or two for each edge.
        let records: std::collections::HashSet<RecordId> =
            self.storage.all_record_ids()?.into_iter().collect();
        Ok(edges
            .into_iter()
            .filter(|(_, from, to)| !records.contains(from) || !records.contains(to))
            .map(|(id, _, _)| id)
            .collect())
    }

    /// Count orphaned edges (edges pointing to deleted records).
    fn count_orphaned_edges(&self) -> usize {
        let graph = self.graph_index.as_deref();
        let orphans = graph.and_then(|graph| self.orphaned_edges(graph).ok());
        orphans.map_or(0, |edges| edges.len())
    }

    /// Remove orphaned edges. Returns count removed.
    pub fn clean_orphaned_edges(&self) -> usize {
        let Some(graph) = self.graph_index.as_deref() else {
            return 0;
        };
        let orphans = match self.orphaned_edges(graph) {
            Ok(orphans) => orphans,
            Err(e) => {
                crate::diagln!("warning: orphaned edges were not looked for: {e}");
                return 0;
            }
        };
        graph.unrelate_batch(&orphans).unwrap_or_else(|e| {
            crate::diagln!("warning: orphaned edges were not all removed: {e}");
            // Some may be: see `GraphIndex::unrelate_batch`.
            let Ok(left) = graph.all_edge_ids() else {
                return 0;
            };
            let left: std::collections::HashSet<&RecordId> =
                left.iter().map(|(edge, _, _)| edge).collect();
            orphans.iter().filter(|edge| !left.contains(edge)).count()
        })
    }

    /// Remove vectors in the default index whose record no longer exists.
    /// Returns how many were removed.
    ///
    /// A vector whose record cannot be read (an I/O error, a body sealed
    /// under another key) is kept: only a record that is certainly gone loses
    /// its vector.
    pub fn clean_orphaned_vectors(&self) -> usize {
        let Some(ref vi) = self.vector_index else {
            return 0;
        };
        let Ok(vec_ids) = vi.all_ids() else {
            return 0;
        };
        let is_orphan = |vid: &RecordId| matches!(self.storage.get(vid), Ok(None));
        let orphans: Vec<RecordId> = vec_ids.into_iter().filter(|vid| is_orphan(vid)).collect();
        // One commit for the lot: a store holding hundreds of orphans would
        // otherwise pay a durable write per vector. The check is repeated as
        // each vector is removed: a record re-inserted under one of these ids
        // since the scan above keeps the vector it was embedded with.
        match vi.remove_batch_if(&orphans, &is_orphan) {
            Ok(removed) => removed,
            Err(e) => {
                crate::diagln!(
                    "warning: removing {} orphaned vector(s) failed: {e}",
                    orphans.len()
                );
                0
            }
        }
    }

    /// Remove the vectors of records deleted while the default vector store
    /// was detached (see [`Axil::delete`]) and clear their notes. Returns how
    /// many vectors were removed.
    ///
    /// Every noted id loses its vector: it was embedded from the deleted
    /// record. An id whose record exists again, re-inserted while the store
    /// was detached and possibly with other text, is then embedded afresh
    /// from that record: a memory record always (the insert gate embeds it),
    /// an internal-table row only when it held a vector, so this replaces
    /// vectors and never adds a code-index one. A failed embed leaves the
    /// record without a vector, which `doctor` reports and heal repairs.
    fn apply_pending_vector_deletes(&self) -> Result<usize> {
        let Some(ref vi) = self.vector_index else {
            return Ok(0);
        };
        let pending = self.storage.pending_vector_deletes()?;
        if pending.is_empty() {
            return Ok(0);
        }
        let back: Vec<(Record, bool)> = pending
            .iter()
            .filter_map(|id| match self.storage.get(id) {
                Ok(Some(record)) => {
                    let had_vector = matches!(vi.get_vector(id), Ok(Some(_)));
                    Some((record, had_vector))
                }
                _ => None,
            })
            .collect();
        let removed = vi.remove_batch(&pending)?;
        for (record, had_vector) in &back {
            let text = if Self::is_embeddable(record) {
                Some(crate::util::searchable_text(&record.data))
            } else if *had_vector {
                Self::writer_text(record).map(|(_, text)| text)
            } else {
                None
            };
            if let Some(text) = text {
                let _ = self.embed_text(&record.id, &text);
            }
        }
        // Cleared only once the vectors are gone, so a failure above leaves
        // the notes for the next open.
        self.storage.clear_pending_vector_deletes(&pending)?;
        Ok(removed)
    }

    /// Remove orphaned FTS entries (indexed docs whose records no longer exist).
    pub fn clean_orphaned_fts(&self) -> usize {
        let mut cleaned = 0;
        if let Some(ref fi) = self.fts_index {
            if let Ok(fts_ids) = fi.all_indexed_ids() {
                for fid in &fts_ids {
                    if self.storage.get(fid).ok().flatten().is_none() {
                        let _ = fi.on_record_delete(fid);
                        cleaned += 1;
                    }
                }
            }
        }
        cleaned
    }

    /// Count expired and superseded records in a single pass over storage.
    fn count_dead_records(&self) -> (usize, usize) {
        let now = chrono::Utc::now();
        let mut expired = 0usize;
        let mut superseded = 0usize;
        // What `is_expired_record` and `is_superseded_record` look for, in
        // every spelling. Few records have it, and decoding all the others
        // kept the database from the prompt hook for seconds during `axil
        // maintain`.
        const KEYS: [&str; 2] = ["valid_until", "superseded"];
        // Records in `compact = "never"` tables are not "dead" — they will
        // never be purged, so counting them would make doctor/session-heal
        // nag (and trigger auto-heal) about records that are kept by design.
        if let Ok(records) = self.storage.scan_records_with_key(&KEYS) {
            for record in &records {
                if self.lifecycle.policy_for(&record.table).compact
                    == crate::config::CompactMode::Never
                {
                    continue;
                }
                if is_expired_record(record, &now) {
                    expired += 1;
                } else if is_purgeable_superseded(record) {
                    superseded += 1;
                }
            }
        }
        (expired, superseded)
    }

    /// Compact the vector index only when the tombstone ratio exceeds
    /// `threshold` (e.g. `HealingConfig::vector_rebuild_threshold`).
    ///
    /// Incremental inserts keep the live graph searchable, so deletes only
    /// accumulate tombstoned nodes; this reclaims them in one rebuild once they
    /// outweigh the live set enough to matter. Returns the number of tombstones
    /// reclaimed (`0` when the ratio was below threshold or there is no vector
    /// index). Intended for the background worker — off the write path.
    pub fn compact_vector_index_if_needed(&self, threshold: f64) -> Result<usize> {
        let Some(ref vi) = self.vector_index else {
            return Ok(0);
        };
        let deleted = vi.deleted_count();
        let live = vi.count();
        let total = live + deleted;
        if total == 0 {
            return Ok(0);
        }
        let ratio = deleted as f64 / total as f64;
        if ratio <= threshold {
            return Ok(0);
        }
        self.vector_rebuild()?;
        Ok(deleted)
    }

    /// Rebuild the vector index to compact tombstones.
    pub fn vector_rebuild(&self) -> Result<crate::diagnostics::VectorRebuildReport> {
        let start = std::time::Instant::now();
        let vi = self.require_vector_index()?;
        let old_size = vi.count();
        let deleted = vi.deleted_count();
        self.purge_unloadable_vectors()?;
        let new_size = vi.rebuild()?;

        self.audit_heal_action(
            "vector_rebuild",
            &format!(
                "rebuilt vector index: {old_size} -> {new_size}, removed {deleted} tombstones"
            ),
        );

        Ok(crate::diagnostics::VectorRebuildReport {
            rebuilt: true,
            reason: if deleted > 0 {
                "deletion_ratio_exceeded".to_string()
            } else {
                "manual".to_string()
            },
            old_size,
            new_size,
            deleted_removed: deleted,
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// Delete the on-disk vector rows that could not be loaded into their
    /// index at open (the `vector_load_skips` problem), in the default index
    /// and every named space. Such rows are invisible to search and can never
    /// load, so nothing is lost; a live record whose row goes is re-embedded
    /// by [`reembed_missing`](Self::reembed_missing). Returns rows removed.
    fn purge_unloadable_vectors(&self) -> Result<usize> {
        let mut purged = 0;
        if let Some(ref vi) = self.vector_index {
            if vi.skipped_at_load() > 0 {
                purged += vi.purge_unloadable()?;
            }
        }
        // Named spaces are best-effort, like the delete fan-out: one bad
        // space must not block repairing the rest.
        if let Some(ref factory) = self.vector_space_factory {
            for space in factory.space_names(&self.path).unwrap_or_default() {
                match self.open_or_create_space(&space, None) {
                    Ok(vi) if vi.skipped_at_load() > 0 => match vi.purge_unloadable() {
                        Ok(n) => purged += n,
                        Err(e) => crate::diagln!(
                            "warning: vector space '{space}' purge of unloadable rows failed: {e}"
                        ),
                    },
                    Ok(_) => {}
                    Err(e) => crate::diagln!(
                        "warning: could not open vector space '{space}' for repair: {e}"
                    ),
                }
            }
        }
        if purged > 0 {
            self.audit_heal_action(
                "purge_unloadable_vectors",
                &format!("removed {purged} unloadable vector row(s)"),
            );
        }
        Ok(purged)
    }

    /// Why the `_entities` key index needs repairing, if it does: it is
    /// stale (the `_entities` list changed without it), or it is current but
    /// disagrees with rows rewritten in place. Both come from a writer that
    /// does not maintain the index, such as an older binary on the same file.
    ///
    /// Verifying a current index decodes every `_entities` row. `None` when
    /// the index is absent (auto-linking builds it on first use), failed (see
    /// [`Axil::entity_key_index_failure`]), in step with the rows, or not used
    /// by this handle.
    pub(crate) fn entity_key_index_drift(&self) -> Option<String> {
        use crate::storage::EntityKeyIndexStatus;
        match self.storage.entity_key_index_status().ok()? {
            EntityKeyIndexStatus::Stale => Some(
                "the _entities key index is stale: _entities changed without it \
                 (written by an older axil binary?)"
                    .to_string(),
            ),
            EntityKeyIndexStatus::Current => match self.storage.verify_entity_key_index() {
                Ok(Some(0)) | Ok(None) | Err(_) => None,
                Ok(Some(n)) => Some(format!(
                    "the _entities key index disagrees with {n} _entities row(s) \
                     rewritten without it (by an older axil binary?)"
                )),
            },
            EntityKeyIndexStatus::Absent | EntityKeyIndexStatus::Failed { .. } => None,
        }
    }

    /// The `_entities` row that stopped the last key index build, while the
    /// `_entities` list has not changed since (so nothing retries the build).
    pub(crate) fn entity_key_index_failure(&self) -> Option<String> {
        match self.storage.entity_key_index_status().ok()? {
            crate::storage::EntityKeyIndexStatus::Failed { row } => Some(row),
            _ => None,
        }
    }

    /// Bring the `_entities` key index in step with the rows: build it when
    /// absent, repair it when stale or when rows were rewritten without it by
    /// an older binary. Decodes every `_entities` row, as a scan does, but
    /// writes only the index entries that differ, and commits nothing when
    /// the index is already current (see
    /// [`Storage::rebuild_entity_key_index`]).
    ///
    /// Returns what was done, or `None` on a read-only handle or one that
    /// does not use the index (an encryption cipher). Auto-linking repairs a
    /// stale index on its own; this is the explicit repair `axil heal
    /// --reindex` runs, and it also covers in-place key rewrites that lookups
    /// cannot see. A row that does not decode fails the repair and is
    /// recorded, see [`Storage::entity_key_index_status`].
    pub fn repair_entity_key_index(&self) -> Result<Option<crate::storage::EntityKeyIndexRebuild>> {
        if self.storage.is_read_only() || !self.storage.entity_key_index_enabled() {
            return Ok(None);
        }
        self.storage.rebuild_entity_key_index().map(Some)
    }

    /// Doctor's view of the `_entities` key index, from the marker and the
    /// list's fingerprint alone; `axil detect` runs the full check that
    /// decodes every row. `None` on a handle that does not use the index.
    fn entity_key_index_check(&self) -> Option<CheckResult> {
        use crate::storage::EntityKeyIndexStatus;
        if !self.storage.entity_key_index_enabled() {
            return None;
        }
        let (status, detail, fix) = match self.storage.entity_key_index_status() {
            Ok(EntityKeyIndexStatus::Current) => (
                Severity::Ok,
                "built and in step with the _entities list".to_string(),
                None,
            ),
            Ok(EntityKeyIndexStatus::Absent) => (
                Severity::Ok,
                "not built yet; the first insert that auto-links builds it".to_string(),
                None,
            ),
            Ok(EntityKeyIndexStatus::Stale) => (
                Severity::Warning,
                "stale: _entities changed without it (written by an older axil binary?); \
                 auto-linking scans _entities until the next insert repairs it"
                    .to_string(),
                Some("axil heal --reindex".to_string()),
            ),
            Ok(EntityKeyIndexStatus::Failed { row }) => (
                Severity::Warning,
                format!(
                    "build failed on _entities row {row}, which does not decode; \
                     auto-linking scans every _entities row on each insert instead"
                ),
                None,
            ),
            Err(e) => (Severity::Warning, format!("status unreadable: {e}"), None),
        };
        Some(CheckResult {
            name: "entity_key_index".to_string(),
            status,
            detail,
            fix,
        })
    }

    /// Detect problems in the database.
    pub fn detect_problems(&self) -> Vec<crate::diagnostics::ProblemDetection> {
        // `count_orphaned_edges` and `count_dead_records` are each a full-DB
        // scan; compute them once and reuse via the shared inner impl.
        self.detect_problems_with(self.count_orphaned_edges(), self.count_dead_records())
    }

    /// Inner impl of [`detect_problems`] that reuses already-computed
    /// orphaned-edge and dead-record counts. [`report`] computes both
    /// counts for its own use and passes them here, so a single `report()`
    /// scans the DB once instead of three times.
    fn detect_problems_with(
        &self,
        orphaned: usize,
        dead_records: (usize, usize),
    ) -> Vec<crate::diagnostics::ProblemDetection> {
        let mut problems = Vec::new();

        if let Some(reason) = self.entity_key_index_drift() {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "entity_key_index_drift".to_string(),
                severity: Severity::Warning,
                message: reason,
                recommendation: "Repair it: axil heal --reindex".to_string(),
                auto_fixable: true,
            });
        }
        if let Some(row) = self.entity_key_index_failure() {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "entity_key_index_build_failed".to_string(),
                severity: Severity::Warning,
                message: format!(
                    "the _entities key index could not be built: row {row} does not decode \
                     (corrupt, or sealed under an encryption key this process does not \
                     have), so auto-linking scans every _entities row on each insert"
                ),
                recommendation: format!(
                    "If the store is encrypted, open it with its key (AXIL_ENC_KEY); \
                     otherwise restore row {row} from a backup. The build is retried \
                     once _entities changes."
                ),
                auto_fixable: false,
            });
        }

        // Vectors present on disk but unloadable into the live index (e.g.
        // written by an older version before insert-time validation). They
        // are invisible to search and can never load; heal purges them (no
        // embedder needed) and then re-embeds any live record they belonged to.
        if let Some(ref vi) = self.vector_index {
            let skipped = vi.skipped_at_load();
            if skipped > 0 {
                problems.push(crate::diagnostics::ProblemDetection {
                    detector: "vector_load_skips".to_string(),
                    severity: Severity::Warning,
                    message: format!(
                        "{skipped} vector(s) on disk could not be loaded into the index \
                         (corrupt, wrong dimensions, non-finite, or all-zero)"
                    ),
                    recommendation: "Rebuild them: axil heal --reindex".to_string(),
                    auto_fixable: true,
                });
            }
        }

        // Hot table imbalance
        if let Ok(tables) = self.tables_with_counts() {
            let total: usize = tables.iter().map(|(_, c)| c).sum();
            if total > 100 {
                for (name, count) in &tables {
                    let ratio = *count as f64 / total as f64;
                    if ratio > 0.9 {
                        problems.push(crate::diagnostics::ProblemDetection {
                            detector: "hot_table_imbalance".to_string(),
                            severity: Severity::Warning,
                            message: format!(
                                "Table '{}' contains {:.0}% of all records ({}/{})",
                                name,
                                ratio * 100.0,
                                count,
                                total
                            ),
                            recommendation: format!(
                                "Consider TTL on '{}' table or separate high-volume data",
                                name
                            ),
                            auto_fixable: false,
                        });
                    }
                }
            }
        }

        for d in &self.degraded_engines {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "engine_unavailable".to_string(),
                severity: Severity::Error,
                message: d.summary(),
                recommendation: d.fix.clone(),
                auto_fixable: false,
            });
        }

        if let Some(ref vi) = self.vector_index {
            let vec_count = vi.count();

            // Vector deletion ratio
            let deleted = vi.deleted_count();
            let total_vec = vec_count + deleted;
            if total_vec > 0 {
                let del_ratio = deleted as f64 / total_vec as f64;
                if del_ratio > 0.2 {
                    problems.push(crate::diagnostics::ProblemDetection {
                        detector: "vector_deletion_ratio".to_string(),
                        severity: Severity::Warning,
                        message: format!(
                            "Vector index deletion ratio is {:.1}% ({} deleted / {} total)",
                            del_ratio * 100.0,
                            deleted,
                            total_vec
                        ),
                        recommendation: "Rebuild vector index: axil heal --reindex".to_string(),
                        auto_fixable: true,
                    });
                }
            }
        }

        // Reverse-orphan reconciliation: records that committed to core storage
        // but never got their vector embedding and/or FTS document. A torn
        // insert fan-out (insert commits first, then swallows embed/index
        // failures) can otherwise leave a stored memory invisible to recall.
        // One scan feeds both the embedding and FTS reconciliation.
        if self.vector_index.is_some() || self.fts_index.is_some() {
            if let Ok(records) = self.storage.scan_all_records() {
                let gap = self.embedding_gap(&records);
                if gap.missing > 0 {
                    // Only auto-fixable when an embedder can regenerate them; a
                    // manual `add_vector` user with no embedder is already gated
                    // out by `embedding_gap`, but guard the flag too.
                    problems.push(crate::diagnostics::ProblemDetection {
                        detector: "missing_embeddings".to_string(),
                        severity: Self::embedding_gap_severity(gap.missing, gap.embeddable),
                        message: format!(
                            "{} of {} record(s) committed without a vector embedding",
                            gap.missing, gap.embeddable
                        ),
                        recommendation: "Re-embed missing records: axil heal --reindex".to_string(),
                        auto_fixable: self.embedder.is_some(),
                    });
                }
                // Not auto-fixable on purpose: embedding these rows moves
                // memory recall rankings, so automatic heals must not do it.
                if let Some(internal) = gap.internal_summary() {
                    problems.push(crate::diagnostics::ProblemDetection {
                        detector: "missing_internal_embeddings".to_string(),
                        severity: Severity::Warning,
                        message: format!("{internal} have no vector embedding"),
                        recommendation: format!(
                            "Restore them on purpose: {INTERNAL_EMBED_EFFECT}. \
                             To embed them: axil heal --embed-internal"
                        ),
                        auto_fixable: false,
                    });
                }

                // The forward direction: vectors whose record is gone. Counting
                // against live ids, not a vectors/records ratio, because many
                // records are never embedded and some `_` tables (code
                // proxies, dep docs) are.
                let orphaned_vectors = self.count_orphaned_vectors(&records);
                if orphaned_vectors > 0 {
                    let vectors = self.vector_index.as_ref().map_or(0, |vi| vi.count());
                    problems.push(crate::diagnostics::ProblemDetection {
                        detector: "orphaned_vectors".to_string(),
                        severity: Self::orphaned_vectors_severity(orphaned_vectors, vectors),
                        message: format!(
                            "{orphaned_vectors} vector(s) belong to records that no longer exist"
                        ),
                        recommendation: "Remove them: axil heal --orphans".to_string(),
                        auto_fixable: true,
                    });
                }

                let missing_fts = self.count_missing_fts(&records);
                if missing_fts > 0 {
                    problems.push(crate::diagnostics::ProblemDetection {
                        detector: "missing_fts".to_string(),
                        severity: Severity::Warning,
                        message: format!(
                            "{} record(s) committed without an FTS document",
                            missing_fts
                        ),
                        recommendation: "Re-index missing records: axil heal --reindex".to_string(),
                        auto_fixable: true,
                    });
                }
            }
        }

        // Orphaned edges (count passed in by the caller)
        if orphaned > 0 {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "orphaned_edges".to_string(),
                severity: Severity::Warning,
                message: format!("{} orphaned edges found", orphaned),
                recommendation: "Clean orphans: axil heal --orphans".to_string(),
                auto_fixable: true,
            });
        }

        // Expired and superseded records pending cleanup (counts passed in)
        let (expired_count, superseded_count) = dead_records;

        if expired_count > 0 {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "expired_records".to_string(),
                severity: if expired_count > 1000 {
                    Severity::Warning
                } else {
                    Severity::Ok
                },
                message: format!("{} expired records pending cleanup", expired_count),
                recommendation: "Run 'axil heal --compact' to purge expired records".to_string(),
                auto_fixable: true,
            });
        }

        if superseded_count > 0 {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "superseded_records".to_string(),
                severity: if superseded_count > 500 {
                    Severity::Warning
                } else {
                    Severity::Ok
                },
                message: format!("{} superseded records pending cleanup", superseded_count),
                recommendation: "Run 'axil heal --compact' to purge superseded records".to_string(),
                auto_fixable: true,
            });
        }

        // Storage efficiency
        let file_size = self.database_size();
        let total = self.total_records().unwrap_or(0);
        if file_size > 10 * 1024 * 1024 && total < 100 {
            problems.push(crate::diagnostics::ProblemDetection {
                detector: "storage_bloat".to_string(),
                severity: Severity::Warning,
                message: format!(
                    "Large file ({}) with few records ({}) — may benefit from compaction",
                    diagnostics::human_bytes(file_size),
                    total
                ),
                recommendation: "Run 'axil compact' to reclaim space".to_string(),
                auto_fixable: true,
            });
        }

        problems
    }

    /// Generate a comprehensive health report with recommendations.
    pub fn report(&self) -> Result<crate::diagnostics::HealthReport> {
        let now = chrono::Utc::now();
        let info = self.info()?;
        let total_records = info.total_records;
        // Both are full-DB scans; compute once and share with detect_problems
        // (which would otherwise recompute them) and the report body below.
        let orphaned_edges = self.count_orphaned_edges();
        let dead_records = self.count_dead_records();
        let problems = self.detect_problems_with(orphaned_edges, dead_records);
        let slow_queries = self.slow_queries(Some(100), None);

        // Compute score (start at 100, subtract for problems)
        let mut score: i32 = 100;
        let mut warnings = 0usize;
        let mut errors = 0usize;
        for p in &problems {
            match p.severity {
                Severity::Error => {
                    score -= 15;
                    errors += 1;
                }
                Severity::Warning => {
                    score -= 5;
                    warnings += 1;
                }
                Severity::Ok => {}
            }
        }
        let score = score.max(0) as u32;

        let overall_health = if score >= 85 {
            "good"
        } else if score >= 60 {
            "warning"
        } else {
            "critical"
        };

        // Expired/superseded counts (computed once above, reused here)
        let (expired_count, superseded_count) = dead_records;
        let live_count = total_records.saturating_sub(expired_count + superseded_count);
        let live_ratio = if total_records > 0 {
            live_count as f64 / total_records as f64
        } else {
            1.0
        };

        // Index stats
        let vec_count = self.vector_index.as_ref().map(|vi| vi.count()).unwrap_or(0);
        let edge_count = self
            .graph_index
            .as_ref()
            .map(|gi| gi.edge_count())
            .unwrap_or(0);
        // orphaned_edges computed once at the top of report()
        let vector_deletion_ratio = self.vector_index.as_ref().map(|vi| {
            let deleted = vi.deleted_count();
            let total = vi.count() + deleted;
            if total > 0 {
                deleted as f64 / total as f64
            } else {
                0.0
            }
        });

        // Build recommendations
        let mut recommendations = Vec::new();
        for p in &problems {
            if p.auto_fixable {
                let priority = match p.severity {
                    Severity::Error => "high",
                    Severity::Warning => "medium",
                    Severity::Ok => "low",
                };
                let command = match p.detector.as_str() {
                    "vector_deletion_ratio"
                    | "vector_load_skips"
                    | "missing_embeddings"
                    | "missing_fts"
                    | "entity_key_index_drift" => "axil heal --reindex",
                    "orphaned_edges" | "orphaned_vectors" => "axil heal --orphans",
                    _ => "axil heal --compact",
                };
                recommendations.push(crate::diagnostics::Recommendation {
                    priority: priority.to_string(),
                    action: p.recommendation.clone(),
                    auto_fixable: true,
                    command: command.to_string(),
                });
            }
        }

        let index_status = if orphaned_edges > 0 || vector_deletion_ratio.unwrap_or(0.0) > 0.15 {
            Severity::Warning
        } else {
            Severity::Ok
        };

        let data_status = if live_ratio < 0.7 {
            Severity::Warning
        } else {
            Severity::Ok
        };

        Ok(crate::diagnostics::HealthReport {
            generated_at: now.to_rfc3339(),
            overall_health: overall_health.to_string(),
            score,
            summary: format!(
                "{} warnings, {} errors. {}",
                warnings,
                errors,
                if score >= 85 {
                    "Database is healthy.".to_string()
                } else {
                    format!("Score: {}/100. Optimization recommended.", score)
                }
            ),
            sections: crate::diagnostics::HealthSections {
                storage: crate::diagnostics::StorageSection {
                    status: if info.total_size > 100 * 1024 * 1024 {
                        Severity::Warning
                    } else {
                        Severity::Ok
                    },
                    size: diagnostics::human_bytes(info.total_size),
                    record_count: total_records,
                    table_count: info.tables.len(),
                },
                performance: crate::diagnostics::PerformanceSection {
                    status: if slow_queries.len() > 10 {
                        Severity::Warning
                    } else {
                        Severity::Ok
                    },
                    slow_queries_count: slow_queries.len(),
                },
                indexes: crate::diagnostics::IndexSection {
                    status: index_status,
                    vectors: vec_count,
                    edges: edge_count,
                    orphaned_edges,
                    vector_deletion_ratio,
                },
                data_quality: crate::diagnostics::DataQualitySection {
                    status: data_status,
                    expired_records: expired_count,
                    superseded_records: superseded_count,
                    live_ratio,
                },
            },
            recommendations,
        })
    }

    /// Run all auto-fixable healing actions.
    ///
    /// If `dry_run` is true, returns what would be fixed without doing it.
    pub fn heal_all(
        &self,
        config: &crate::config::HealingConfig,
        dry_run: bool,
    ) -> Result<crate::diagnostics::SelfHealReport> {
        let start = std::time::Instant::now();
        let mut actions = Vec::new();

        if dry_run {
            // Detect problems and report what would be done
            let problems = self.detect_problems();
            for p in &problems {
                if p.auto_fixable {
                    // Purge-type fixes are gated on auto_compact below — keep
                    // the dry-run preview consistent with the real run.
                    let purge_type = matches!(
                        p.detector.as_str(),
                        "expired_records" | "superseded_records" | "storage_bloat"
                    );
                    if purge_type && !config.auto_compact {
                        actions.push(crate::diagnostics::HealAction {
                            action: p.detector.clone(),
                            result: format!(
                                "[dry-run] skipped (healing.auto_compact = false): {}",
                                p.message
                            ),
                        });
                        continue;
                    }
                    actions.push(crate::diagnostics::HealAction {
                        action: p.detector.clone(),
                        result: format!("[dry-run] would fix: {}", p.message),
                    });
                }
            }
            return Ok(crate::diagnostics::SelfHealReport {
                healed: false,
                actions,
                duration_ms: start.elapsed().as_secs_f64() * 1000.0,
            });
        }

        // 1. Compact (expired + superseded + orphans). `auto_compact = false`
        // makes compaction manual-only (`axil heal --compact` / `axil compact`)
        // — heal_all is what the session-close hook runs, so this knob is the
        // operator's way to keep automatic healing from ever hard-deleting.
        if config.auto_compact {
            let compact_report = self.compact()?;
            if compact_report.compacted {
                actions.push(crate::diagnostics::HealAction {
                    action: "compact".to_string(),
                    result: format!(
                        "purged {} expired, {} superseded, {} orphaned edges, {} orphaned vectors",
                        compact_report.purged_expired,
                        compact_report.purged_superseded,
                        compact_report.cleaned_orphaned_edges,
                        compact_report.cleaned_orphaned_vectors,
                    ),
                });
            }
        } else {
            // Orphan cleanup is referential-integrity repair, not record
            // deletion — it stays on even when purging is manual-only.
            // Otherwise a dangling edge/vector would be redetected as
            // auto-fixable forever with nothing ever fixing it.
            let cleaned_edges = self.clean_orphaned_edges();
            let cleaned_vectors = self.clean_orphaned_vectors();
            let cleaned_fts = self.clean_orphaned_fts();
            if cleaned_edges + cleaned_vectors + cleaned_fts > 0 {
                actions.push(crate::diagnostics::HealAction {
                    action: "clean_orphans".to_string(),
                    result: format!(
                        "removed {cleaned_edges} orphaned edges, {cleaned_vectors} orphaned \
                         vectors, {cleaned_fts} orphaned FTS entries",
                    ),
                });
            }
            let (expired, superseded) = self.count_dead_records();
            if expired + superseded > 0 {
                actions.push(crate::diagnostics::HealAction {
                    action: "compact_skipped".to_string(),
                    result: format!(
                        "{expired} expired + {superseded} superseded records pending; \
                         healing.auto_compact = false — run 'axil heal --compact' to purge",
                    ),
                });
            }
        }

        // Drop vector rows that can never load (`vector_load_skips`); step 3
        // re-embeds any live record they belonged to.
        let purged = self.purge_unloadable_vectors()?;
        if purged > 0 {
            actions.push(crate::diagnostics::HealAction {
                action: "purge_unloadable_vectors".to_string(),
                result: format!("removed {purged} unloadable vector row(s)"),
            });
        }

        // An `_entities` key index an older binary left behind the rows. A
        // stale one also repairs itself on the next auto-link; one that
        // missed an in-place key rewrite only repairs here. The repair writes
        // nothing when the index is in step. An absent index is left for
        // auto-linking to build, and a failed one for diagnostics to report
        // (no heal can fix a row that does not decode).
        if !self.storage.is_read_only() {
            use crate::storage::EntityKeyIndexStatus;
            let status = self.storage.entity_key_index_status().ok();
            if let Some(EntityKeyIndexStatus::Current | EntityKeyIndexStatus::Stale) = status {
                let result = match self.repair_entity_key_index() {
                    Ok(Some(r)) if r.written => Some(format!(
                        "repaired the _entities key index left behind by a writer that does \
                         not maintain it (an older axil binary?): re-indexed {} of {} row(s)",
                        r.changed, r.rows
                    )),
                    Ok(_) => None,
                    Err(e) => Some(format!("_entities key index repair failed: {e}")),
                };
                if let Some(result) = result {
                    actions.push(crate::diagnostics::HealAction {
                        action: "entity_key_index_rebuild".to_string(),
                        result,
                    });
                }
            }
        }

        // 2. Rebuild vector index if needed
        if let Some(ref vi) = self.vector_index {
            let deleted = vi.deleted_count();
            let total = vi.count() + deleted;
            if total > 0 {
                let ratio = deleted as f64 / total as f64;
                if ratio > config.vector_rebuild_threshold {
                    let rebuild_report = self.vector_rebuild()?;
                    actions.push(crate::diagnostics::HealAction {
                        action: "vector_rebuild".to_string(),
                        result: format!(
                            "rebuilt: {} -> {}, removed {} tombstones",
                            rebuild_report.old_size,
                            rebuild_report.new_size,
                            rebuild_report.deleted_removed,
                        ),
                    });
                }
            }
        }

        // 3. Re-embed / re-index records lost by a torn insert fan-out (records
        // that committed to core storage but never got their vector embedding
        // and/or FTS document).
        let (reembedded, refts) = self.reembed_missing()?;
        if reembedded > 0 || refts > 0 {
            actions.push(crate::diagnostics::HealAction {
                action: "reembed_missing".to_string(),
                result: format!(
                    "restored {reembedded} missing embeddings, {refts} missing FTS docs"
                ),
            });
        }

        // The `compact_skipped` entry is informational (nothing changed), so
        // it must not report the database as healed — session-heal logs would
        // otherwise claim a successful repair every session while the same
        // records stay pending.
        let healed = actions.iter().any(|a| a.action != "compact_skipped");
        Ok(crate::diagnostics::SelfHealReport {
            healed,
            actions,
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// Check if compaction is needed based on config thresholds.
    pub fn needs_compaction(&self, config: &crate::config::HealingConfig) -> bool {
        let total = self.total_records().unwrap_or(0);
        if total == 0 {
            return false;
        }

        let (expired, superseded) = self.count_dead_records();

        if expired >= config.compact_expired_threshold {
            return true;
        }
        if superseded >= config.compact_superseded_threshold {
            return true;
        }

        // Check live ratio
        let dead = expired + superseded;
        let live_ratio = if total > 0 {
            (total - dead) as f64 / total as f64
        } else {
            1.0
        };
        if live_ratio < config.compact_live_ratio_threshold {
            return true;
        }

        false
    }

    /// Take a metrics snapshot for trend tracking.
    pub fn snapshot_metrics(&self) -> Result<crate::diagnostics::MetricsHistoryEntry> {
        let now = chrono::Utc::now();
        let info = self.info()?;
        let total = info.total_records;

        let vec_count = self.vector_index.as_ref().map(|vi| vi.count()).unwrap_or(0);
        let edge_count = self
            .graph_index
            .as_ref()
            .map(|gi| gi.edge_count())
            .unwrap_or(0);

        // Compute live ratio via shared scan
        let (expired, superseded) = self.count_dead_records();
        let dead = expired + superseded;
        let live_ratio = if total > 0 {
            (total - dead) as f64 / total as f64
        } else {
            1.0
        };

        let entry = crate::diagnostics::MetricsHistoryEntry {
            timestamp: now.to_rfc3339(),
            record_count: total,
            file_size_bytes: info.total_size,
            vector_count: vec_count,
            edge_count,
            live_ratio,
        };

        // Persist to storage
        let key = now.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        if let Ok(bytes) = serde_json::to_vec(&entry) {
            let _ = self.storage.append_metrics_snapshot(&key, &bytes);
            // Keep at most 365 daily snapshots
            let _ = self.storage.trim_metrics_history(365);
        }

        Ok(entry)
    }

    /// Get trend data over a period.
    pub fn trends(&self, days: u64) -> Result<crate::diagnostics::TrendReport> {
        // Load a generous number of entries, then filter by actual timestamp
        let raw = self.storage.list_metrics_history(10_000)?;
        let cutoff = chrono::Utc::now() - chrono::Duration::days(days.min(36500) as i64);
        let cutoff_str = cutoff.to_rfc3339();

        let entries: Vec<crate::diagnostics::MetricsHistoryEntry> = raw
            .into_iter()
            .filter_map(|(_, bytes)| serde_json::from_slice(&bytes).ok())
            .filter(|e: &crate::diagnostics::MetricsHistoryEntry| {
                e.timestamp.as_str() >= cutoff_str.as_str()
            })
            .collect();

        let mut trends = std::collections::BTreeMap::new();

        if entries.len() >= 2 {
            let newest = &entries[0]; // newest first from storage
            let oldest = entries.last().unwrap();

            // Record count trend
            trends.insert(
                "record_count".to_string(),
                make_trend(oldest.record_count as f64, newest.record_count as f64),
            );

            // File size trend
            trends.insert(
                "file_size_bytes".to_string(),
                make_trend(oldest.file_size_bytes as f64, newest.file_size_bytes as f64),
            );

            // Vector count trend
            trends.insert(
                "vector_count".to_string(),
                make_trend(oldest.vector_count as f64, newest.vector_count as f64),
            );

            // Live ratio trend
            let lr_trend = make_trend(oldest.live_ratio, newest.live_ratio);
            let alert = if newest.live_ratio < 0.7 {
                Some("compact recommended".to_string())
            } else {
                None
            };
            trends.insert(
                "live_ratio".to_string(),
                crate::diagnostics::MetricTrend { alert, ..lr_trend },
            );
        }

        Ok(crate::diagnostics::TrendReport {
            period: format!("{}d", days),
            snapshots: entries.len(),
            trends,
        })
    }

    /// Log a heal action to the audit trail.
    fn audit_heal_action(&self, action: &str, detail: &str) {
        if !self
            .audit_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let entry = crate::metrics::AuditEntry {
            timestamp: chrono::Utc::now().to_rfc3339(),
            operation: format!("heal:{}", action),
            record_id: String::new(),
            table: detail.to_string(),
        };
        if let Ok(bytes) = serde_json::to_vec(&entry) {
            let key = self.log_key();
            let _ = self.storage.append_audit(&key, &bytes);
        }
    }

    // ── File Management ─────────────────────────────────────────────

    /// Get the base database path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Flush every engine's buffered state to its backing file.
    ///
    /// Most engines commit each write synchronously, so this is a no-op for
    /// them; the Tantivy FTS engine buffers documents and overrides
    /// [`Engine::flush`] to commit. Called before [`Axil::branch_create`] copies
    /// the companion files so each one reflects every committed record.
    fn flush_engines(&self) -> Result<()> {
        for plugin in &self.plugins {
            plugin.flush()?;
        }
        if let Some(ref v) = self.vector_index {
            v.flush()?;
        }
        if let Some(ref g) = self.graph_index {
            g.flush()?;
        }
        if let Some(ref ts) = self.timeseries_index {
            ts.flush()?;
        }
        if let Some(ref f) = self.fts_index {
            f.flush()?;
        }
        Ok(())
    }

    /// Create a point-in-time-consistent branch from this live handle.
    ///
    /// A branch is a file-level copy of the core `.axil` plus every companion
    /// file ([`branch_create`](crate::branch::branch_create) documents the
    /// layout). Driving it from the live handle makes the copy internally
    /// consistent under Axil's single-writer model:
    ///
    /// 1. While this handle is open it holds redb's **exclusive** OS write lock,
    ///    so no other process can mutate the database.
    /// 2. [`flush_engines`](Self::flush_engines) commits any buffered engine
    ///    state (notably the FTS index) so every companion file is current,
    ///    and waits for the FTS index's background segment merges, which
    ///    would otherwise go on rewriting and deleting its files after the
    ///    handle is dropped.
    /// 3. The handle is then **dropped**, releasing the OS lock, and only then
    ///    are the files copied. On Windows, redb holds a byte-range lock on the
    ///    core file for the lifetime of the [`Database`], so an open file cannot
    ///    be copied (`fs::copy` fails with a lock violation). On Unix the copy
    ///    of an open file succeeds, but redb keeps the on-disk header marked
    ///    "recovery required" until a clean close, so the branch would open
    ///    through a full repair. Closing first is what yields a clean snapshot
    ///    on every platform. Single-writer means a brief in-process quiesce is
    ///    sufficient — there is no need to hold the OS lock during the byte copy.
    ///
    /// Taking `self` by value enforces at the type level that no mutation method
    /// can run on this handle once the branch operation has begun.
    pub fn branch_create(self, name: &str) -> Result<PathBuf> {
        // Validate before flushing/closing so a bad name is a cheap rejection.
        crate::branch::validate_branch_name(name)?;
        self.flush_engines()?;
        let db_path = self.path.clone();
        // Drop every redb handle (core + companions) so the files are unlocked
        // for copying. This is the quiesce point: no writer is active and all
        // committed state is on disk.
        drop(self);
        crate::branch::copy_branch_files(&db_path, name)
    }

    /// List all files belonging to this database (core + companions).
    pub fn files(&self) -> Vec<PathBuf> {
        self.files_with_roles()
            .into_iter()
            .map(|(p, _, _)| p)
            .collect()
    }

    /// Total bytes across all files belonging to this database.
    pub fn database_size(&self) -> u64 {
        self.files_with_roles()
            .into_iter()
            .map(|(_, _, size)| size)
            .sum()
    }

    /// Unified database info including plugin stats.
    pub fn info(&self) -> Result<DatabaseInfo> {
        let files = self.files_with_roles();
        let total_size = files.iter().map(|(_, _, s)| s).sum();
        let total_records = self.total_records()?;
        let tables = self.tables_with_counts()?;

        let mut plugins = BTreeMap::new();
        if let Some(ref vi) = self.vector_index {
            let mut vector = serde_json::json!({
                "count": vi.count(),
                "dimensions": vi.dimensions(),
            });
            if let Some(model) = vi.embedding_model() {
                vector["model"] = serde_json::json!(model);
                if vi.embedding_model_assumed() {
                    vector["model_assumed"] = serde_json::json!(true);
                }
            }
            plugins.insert("vector".to_string(), vector);
        }
        if self.graph_index.is_some() {
            plugins.insert(
                "graph".to_string(),
                serde_json::json!({
                    "enabled": true,
                }),
            );
        }
        if let Some(ref tsi) = self.timeseries_index {
            plugins.insert(
                "timeseries".to_string(),
                serde_json::json!({
                    "entries": tsi.entry_count(),
                }),
            );
        }
        if self.fts_index.is_some() {
            plugins.insert(
                "fts".to_string(),
                serde_json::json!({
                    "enabled": true,
                }),
            );
        }

        Ok(DatabaseInfo {
            path: self.path.clone(),
            files,
            total_size,
            total_records,
            tables,
            plugins,
        })
    }

    /// Internal: collect all files with their roles and sizes in one pass.
    fn files_with_roles(&self) -> Vec<(PathBuf, String, u64)> {
        let mut files = Vec::new();
        let core_size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        files.push((self.path.clone(), "core".to_string(), core_size));

        for &(suffix, role) in COMPANION_SUFFIXES {
            let p = companion_path(&self.path, suffix);
            if p.exists() {
                let size = if p.is_dir() {
                    // For directory-based companions (e.g. .fts/), sum file sizes.
                    dir_size(&p)
                } else {
                    std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0)
                };
                files.push((p, role.to_string(), size));
            }
        }
        files
    }

    // ── Diagnostics API ────────────────────────────────────────────────

    /// Get the metrics collector.
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Enable or disable the audit trail.
    pub fn set_audit_enabled(&self, enabled: bool) {
        self.audit_enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Set the slow query threshold in milliseconds.
    pub fn set_slow_query_threshold(&mut self, ms: f64) {
        self.slow_query_threshold_ms = ms;
    }

    /// Generate a unique, sortable key for log entries.
    fn log_key(&self) -> String {
        let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let seq = self
            .log_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("{ts}:{seq:06}")
    }

    /// Record a slow query if the duration exceeds the threshold.
    /// Persisted to the database so entries survive across CLI invocations.
    pub fn record_slow_query(&self, command: &str, duration_ms: f64, result_count: usize) {
        if duration_ms < self.slow_query_threshold_ms {
            return;
        }
        let entry = SlowQueryEntry {
            timestamp: chrono::Utc::now().to_rfc3339(),
            command: command.to_string(),
            duration_ms,
            result_count,
        };
        if let Ok(bytes) = serde_json::to_vec(&entry) {
            let key = self.log_key();
            let _ = self.storage.append_slow_query(&key, &bytes);
            let _ = self.storage.trim_slow_queries(MAX_SLOW_QUERIES);
        }
    }

    /// Get the slow query log. Entries are returned newest first.
    pub fn slow_queries(&self, limit: Option<usize>, after: Option<&str>) -> Vec<SlowQueryEntry> {
        let max = limit.unwrap_or(MAX_SLOW_QUERIES);
        let raw = self.storage.list_slow_queries(max).unwrap_or_default();
        raw.into_iter()
            .filter_map(|(_, bytes)| serde_json::from_slice::<SlowQueryEntry>(&bytes).ok())
            .filter(|e| after.is_none_or(|a| e.timestamp.as_str() > a))
            .collect()
    }

    /// Clear the slow query log.
    pub fn clear_slow_queries(&self) {
        let _ = self.storage.clear_slow_queries();
    }

    /// Record an audit log entry. Persisted to the database.
    /// Storage-only update bypass for internal index maintainers that
    /// need to write back metadata onto a record without re-triggering
    /// `Axil::update`'s hook chain (which would recurse through
    /// `code_refs::sync_for_record`).
    pub(crate) fn storage_update_raw(&self, id: &RecordId, data: Value) -> Result<Record> {
        self.storage.update(id, data)
    }

    fn audit(&self, operation: &str, record_id: &RecordId, table: &str) {
        if !self
            .audit_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        // Skip internal index-maintenance writes (`_idx_*`, `_entities`,
        // `_scip_aliases`, `_recall_chunks`, …). The per-record audit log
        // records user-visible operations; index churn is noise. Bulk
        // imports that DO need their internal rows audited go through
        // `audit_inserts`, which bypasses this skip on purpose.
        if table.starts_with('_') {
            return;
        }
        self.write_audit_entries(operation, [(record_id, table)]);
    }

    /// Append an audit entry for each of these records and their tables, all
    /// in one transaction.
    ///
    /// Unconditional: callers own the `audit_enabled` gate and any
    /// table-prefix filtering. Shared by `audit` (per-record, user
    /// tables) and by `audit_inserts` and `audit_deletes` (bulk imports,
    /// internal tables).
    fn write_audit_entries<'r>(
        &self,
        operation: &str,
        records: impl IntoIterator<Item = (&'r RecordId, &'r str)>,
    ) {
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        for (record_id, table) in records {
            let entry = AuditEntry {
                timestamp: chrono::Utc::now().to_rfc3339(),
                operation: operation.to_string(),
                record_id: record_id.to_string(),
                table: table.to_string(),
            };
            if let Ok(bytes) = serde_json::to_vec(&entry) {
                entries.push((self.log_key(), bytes));
            }
        }
        let _ = self.storage.append_audit_batch(&entries, MAX_AUDIT_ENTRIES);
    }

    /// Get the audit log. Entries are returned newest first.
    pub fn audit_log(
        &self,
        limit: Option<usize>,
        after: Option<&str>,
        table: Option<&str>,
        op: Option<&str>,
    ) -> Vec<AuditEntry> {
        let max = limit.unwrap_or(MAX_AUDIT_ENTRIES);
        let raw = self.storage.list_audit(max).unwrap_or_default();
        raw.into_iter()
            .filter_map(|(_, bytes)| serde_json::from_slice::<AuditEntry>(&bytes).ok())
            .filter(|e| {
                if let Some(after) = after {
                    if e.timestamp.as_str() <= after {
                        return false;
                    }
                }
                if let Some(table) = table {
                    if e.table != table {
                        return false;
                    }
                }
                if let Some(op) = op {
                    if e.operation != op {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    /// Clear the audit log.
    pub fn clear_audit_log(&self) {
        let _ = self.storage.clear_audit();
    }

    /// Run comprehensive health checks on the database.
    pub fn doctor(&self) -> Result<DoctorReport> {
        let mut checks = Vec::new();

        // 1. Database file readable and valid
        let total = match self.storage.total_records() {
            Ok(n) => {
                checks.push(CheckResult {
                    name: "database_readable".to_string(),
                    status: Severity::Ok,
                    detail: format!("database file valid, {n} records"),
                    fix: None,
                });
                n
            }
            Err(e) => {
                checks.push(CheckResult {
                    name: "database_readable".to_string(),
                    status: Severity::Error,
                    detail: format!("database read error: {e}"),
                    fix: None,
                });
                0
            }
        };

        // 2. Record integrity — count all records
        let tables = self.storage.tables_with_counts().unwrap_or_default();
        let table_sum: usize = tables.iter().map(|(_, c)| c).sum();
        if total == table_sum {
            checks.push(CheckResult {
                name: "record_integrity".to_string(),
                status: Severity::Ok,
                detail: format!("{total} records verified across {} tables", tables.len()),
                fix: None,
            });
        } else {
            checks.push(CheckResult {
                name: "record_integrity".to_string(),
                status: Severity::Warning,
                detail: format!("record count mismatch: total={total} but table sum={table_sum}"),
                fix: Some("axil compact".to_string()),
            });
        }

        // An Engine found on disk but not attached means some retrieval runs
        // without it (recall without vectors), which a green report would hide.
        for d in &self.degraded_engines {
            checks.push(CheckResult {
                name: format!("{}_engine", d.engine),
                status: Severity::Error,
                detail: d.summary(),
                fix: Some(d.fix.clone()),
            });
        }

        // Reconcile the vector and FTS indexes against live records once: a
        // torn insert can commit a record but skip its embedding/FTS document,
        // leaving the memory invisible to recall. Scan a single time and share
        // the slice between both index checks below.
        let index_scan = if self.vector_index.is_some() || self.fts_index.is_some() {
            self.storage.scan_all_records().ok()
        } else {
            None
        };

        // 3. Vector index sync
        if let Some(ref vi) = self.vector_index {
            let vec_count = vi.count();
            let gap = index_scan
                .as_ref()
                .map(|recs| self.embedding_gap(recs))
                .unwrap_or_default();
            // Name the model whose vectors these are: two models of the same
            // width write vectors that cannot be compared.
            let mut indexed = format!(
                "{vec_count} vectors indexed, dimensions={}",
                vi.dimensions()
            );
            if let Some(model) = vi.embedding_model() {
                indexed.push_str(&format!(", model={model}"));
                if vi.embedding_model_assumed() {
                    indexed.push_str(
                        " (assumed: the store predates model records, and names none until \
                         its next vector write)",
                    );
                }
            }
            if gap.waiting > 0 {
                indexed.push_str(&format!(
                    "; {} row(s) of the code index still wait for their vector, and until then \
                     code is searched by its words. If no run is making them, `axil index` does",
                    gap.waiting
                ));
            }
            if gap.is_empty() {
                checks.push(CheckResult {
                    name: "vector_index".to_string(),
                    status: Severity::Ok,
                    detail: indexed,
                    fix: None,
                });
            } else {
                let mut detail = indexed;
                if gap.missing > 0 {
                    detail.push_str(&format!(
                        "; {} of {} record(s) missing an embedding, so recall can find them \
                         only by keyword",
                        gap.missing, gap.embeddable
                    ));
                }
                if let Some(internal) = gap.internal_summary() {
                    detail.push_str(&format!(
                        "; {internal} missing an embedding, so code search, dep docs and \
                         recall match them only by keyword. Backfilling is a ranking change: \
                         {INTERNAL_EMBED_EFFECT}"
                    ));
                }
                checks.push(CheckResult {
                    name: "vector_index".to_string(),
                    status: gap.severity(),
                    detail,
                    fix: Some(gap.fix().to_string()),
                });
            }

            // The forward direction: vectors whose record is gone, and notes
            // of deletes this handle was opened not to apply.
            let orphaned = index_scan
                .as_ref()
                .map(|recs| self.count_orphaned_vectors(recs))
                .unwrap_or(0);
            let noted = self
                .storage
                .pending_vector_deletes()
                .map_or(0, |ids| ids.len());
            if orphaned == 0 && noted == 0 {
                checks.push(CheckResult {
                    name: "orphaned_vectors".to_string(),
                    status: Severity::Ok,
                    detail: format!("{vec_count} vectors, no orphans"),
                    fix: None,
                });
            } else {
                let mut detail = format!(
                    "{orphaned} of {vec_count} vectors belong to records that no longer \
                     exist; recall fetches them and then drops them, so each one takes a \
                     live record's candidate slot"
                );
                if noted > 0 {
                    detail.push_str(&format!(
                        "; {noted} delete(s) made while the vector store was detached are \
                         not applied yet (the next writable open applies them)"
                    ));
                }
                checks.push(CheckResult {
                    name: "orphaned_vectors".to_string(),
                    status: Self::orphaned_vectors_severity(orphaned, vec_count),
                    detail,
                    fix: Some("axil heal --orphans".to_string()),
                });
            }
        }

        if let Some(check) = self.entity_key_index_check() {
            checks.push(check);
        }

        // 4. Graph: orphaned edges
        if let Some(ref gi) = self.graph_index {
            let edge_count = gi.edge_count();
            checks.push(match self.orphaned_edges(gi.as_ref()).map(|e| e.len()) {
                Err(e) => CheckResult {
                    name: "graph_store".to_string(),
                    status: Severity::Error,
                    detail: format!("the graph can't be read: {e}"),
                    fix: None,
                },
                Ok(0) => CheckResult {
                    name: "orphaned_edges".to_string(),
                    status: Severity::Ok,
                    detail: format!("{edge_count} edges, no orphans"),
                    fix: None,
                },
                Ok(orphaned) => CheckResult {
                    name: "orphaned_edges".to_string(),
                    status: Severity::Warning,
                    detail: format!("{orphaned} orphaned edges found (of {edge_count} total)"),
                    fix: Some("axil heal".to_string()),
                },
            });
            // Past it every new link is refused, a memory's as well as an
            // index's. Say so while there is room to do something about it.
            let is_near = |limit: &usize| edge_count >= limit - limit / 5;
            if let Some(limit) = gi.edge_limit().filter(is_near) {
                checks.push(CheckResult {
                    name: "edge_limit".to_string(),
                    status: Severity::Warning,
                    detail: format!("{edge_count} edges, and the graph takes {limit}"),
                    fix: Some(
                        "axil scip refresh, after leaving generated and vendored code out of \
                         what is indexed"
                            .to_string(),
                    ),
                });
            }
        }

        // 5. Timeseries index
        if let Some(ref tsi) = self.timeseries_index {
            let entry_count = tsi.entry_count();
            checks.push(CheckResult {
                name: "timeseries_index".to_string(),
                status: Severity::Ok,
                detail: format!("{entry_count} time entries indexed"),
                fix: None,
            });
        }

        // 6. FTS index
        if self.fts_index.is_some() {
            let missing = index_scan
                .as_ref()
                .map(|recs| self.count_missing_fts(recs))
                .unwrap_or(0);
            if missing == 0 {
                checks.push(CheckResult {
                    name: "fts_index".to_string(),
                    status: Severity::Ok,
                    detail: "FTS index present".to_string(),
                    fix: None,
                });
            } else {
                checks.push(CheckResult {
                    name: "fts_index".to_string(),
                    status: Severity::Warning,
                    detail: format!("FTS index present; {missing} record(s) missing an FTS document"),
                    fix: Some("axil heal --reindex".to_string()),
                });
            }
        }

        // 7. Storage fragmentation estimate
        let info = self.info()?;
        let file_size = info.total_size;
        if file_size > 10 * 1024 * 1024 && total < 100 {
            checks.push(CheckResult {
                name: "storage_efficiency".to_string(),
                status: Severity::Warning,
                detail: format!(
                    "large file ({}) with few records ({total}) — may benefit from compaction",
                    diagnostics::human_bytes(file_size)
                ),
                fix: Some("axil compact".to_string()),
            });
        } else {
            checks.push(CheckResult {
                name: "storage_efficiency".to_string(),
                status: Severity::Ok,
                detail: format!(
                    "{} total, {total} records",
                    diagnostics::human_bytes(file_size)
                ),
                fix: None,
            });
        }

        // 8. Lifecycle policy config: a malformed entry already failed safe,
        // but the author has to fix the file for it to say what they meant.
        if !self.lifecycle_warnings.is_empty() {
            checks.push(CheckResult {
                name: "lifecycle_config".to_string(),
                status: Severity::Warning,
                detail: self.lifecycle_warnings.join("; "),
                fix: Some(
                    "fix the [lifecycle.tables.<table>] entries in axil.toml \
                     (valid knobs: supersede = true|false, decay = true|false, \
                     compact = \"auto\"|\"never\")"
                        .to_string(),
                ),
            });
        }

        Ok(DoctorReport::from_checks(checks))
    }

    /// Collect comprehensive database statistics.
    /// Compute activation-level statistics for records in a table (or all tables).
    pub fn activation_stats(
        &self,
        table_filter: Option<&str>,
        config: &crate::activation::ActivationConfig,
    ) -> Result<crate::activation::ActivationStats> {
        let now = chrono::Utc::now();
        let records = if let Some(table) = table_filter {
            self.storage.list(table, usize::MAX, 0)?
        } else {
            let mut all = Vec::new();
            for table in self.storage.tables()? {
                all.extend(self.storage.list(&table, usize::MAX, 0)?);
            }
            all
        };
        Ok(crate::activation::compute_stats(
            &records,
            &now,
            config.half_life_days,
        ))
    }

    pub fn stats(&self, table_filter: Option<&str>) -> Result<DatabaseStats> {
        let info = self.info()?;
        let snap = self.metrics.snapshot();

        let tables_json = if let Some(filter) = table_filter {
            let count = self.storage.count(filter).unwrap_or(0);
            serde_json::json!({ filter: count })
        } else {
            let mut map = serde_json::Map::new();
            for (name, count) in &info.tables {
                map.insert(name.clone(), serde_json::json!(count));
            }
            Value::Object(map)
        };

        let vec_count = self.vector_index.as_ref().map(|vi| vi.count()).unwrap_or(0);
        let vec_dims = self
            .vector_index
            .as_ref()
            .map(|vi| vi.dimensions())
            .unwrap_or(0);
        let edge_count = self
            .graph_index
            .as_ref()
            .map(|gi| gi.edge_count())
            .unwrap_or(0);
        let ts_entries = self
            .timeseries_index
            .as_ref()
            .map(|tsi| tsi.entry_count())
            .unwrap_or(0);

        // Build performance JSON from latency percentiles.
        let perf =
            serde_json::to_value(&snap.latencies).unwrap_or(Value::Object(Default::default()));

        Ok(DatabaseStats {
            database: DatabaseMeta {
                path: info.path.display().to_string(),
                size_bytes: info.total_size,
                size_human: diagnostics::human_bytes(info.total_size),
                created: snap.db_created_at,
                last_write: snap.last_write_at,
                last_read: snap.last_read_at,
            },
            records: RecordStats {
                total: info.total_records,
                tables: tables_json,
            },
            indexes: crate::diagnostics::IndexStats {
                vectors: vec_count,
                vector_dimensions: vec_dims,
                fts_enabled: self.fts_index.is_some(),
                edges: edge_count,
                timeseries_entries: ts_entries,
            },
            performance: perf,
        })
    }

    /// Run built-in micro-benchmarks.
    ///
    /// With a vector index, the first search runs untimed by the per-search
    /// loop and is reported as `vector_index_warmup`: it may build the index's
    /// search structure, a one-off cost that would otherwise be averaged into
    /// `vector_search_*`.
    pub fn bench(&self) -> Result<BenchReport> {
        let mut results = Vec::new();

        // Insert benchmark: 1000 records
        let bench_table = "_bench_tmp";
        let insert_count = 1000usize;
        let start = std::time::Instant::now();
        let mut ids = Vec::with_capacity(insert_count);
        for i in 0..insert_count {
            let r = self.insert(
                bench_table,
                serde_json::json!({"i": i, "text": "benchmark record"}),
            )?;
            ids.push(r.id);
        }
        let insert_elapsed = start.elapsed();
        let insert_ops = insert_count as f64 / insert_elapsed.as_secs_f64();
        let insert_per = insert_elapsed.as_secs_f64() * 1000.0 / insert_count as f64;
        results.push(BenchResult {
            name: format!("insert_{insert_count}"),
            ops_per_sec: insert_ops,
            avg_ms: insert_per,
            iterations: insert_count,
        });

        // Get benchmark
        let get_count = 1000usize.min(ids.len());
        let start = std::time::Instant::now();
        for id in ids.iter().take(get_count) {
            let _ = self.get(id)?;
        }
        let get_elapsed = start.elapsed();
        let get_ops = get_count as f64 / get_elapsed.as_secs_f64();
        let get_per = get_elapsed.as_secs_f64() * 1000.0 / get_count as f64;
        results.push(BenchResult {
            name: format!("get_{get_count}"),
            ops_per_sec: get_ops,
            avg_ms: get_per,
            iterations: get_count,
        });

        // Vector search benchmark (if index configured)
        if let Some(ref vi) = self.vector_index {
            let dims = vi.dimensions();
            let query: Vec<f32> = (0..dims).map(|i| (i as f32 * 0.01).sin()).collect();
            // An index may build its search structure on the first query (the
            // HNSW graph is built lazily above the exact-scan size). Averaged
            // into the loop below, that one-off cost would pass for per-search
            // latency, so it is timed and reported on its own.
            let start = std::time::Instant::now();
            let _ = vi.search(&query, 5)?;
            let warmup_elapsed = start.elapsed();
            results.push(BenchResult {
                name: "vector_index_warmup".to_string(),
                ops_per_sec: 1.0 / warmup_elapsed.as_secs_f64(),
                avg_ms: warmup_elapsed.as_secs_f64() * 1000.0,
                iterations: 1,
            });

            let search_count = 100;
            let start = std::time::Instant::now();
            for _ in 0..search_count {
                let _ = vi.search(&query, 5)?;
            }
            let search_elapsed = start.elapsed();
            let search_ops = search_count as f64 / search_elapsed.as_secs_f64();
            let search_per = search_elapsed.as_secs_f64() * 1000.0 / search_count as f64;
            results.push(BenchResult {
                name: format!("vector_search_{}_top5", vi.count()),
                ops_per_sec: search_ops,
                avg_ms: search_per,
                iterations: search_count,
            });
        }

        // FTS benchmark (if index configured)
        if let Some(ref fi) = self.fts_index {
            // Index some text first.
            for (i, id) in ids.iter().enumerate().take(100) {
                let _ = fi.index_text(
                    id,
                    "text",
                    &format!("benchmark record number {i} with some text"),
                );
            }
            let fts_count = 100;
            let start = std::time::Instant::now();
            for _ in 0..fts_count {
                let _ = fi.search_text("benchmark record", 10)?;
            }
            let fts_elapsed = start.elapsed();
            let fts_ops = fts_count as f64 / fts_elapsed.as_secs_f64();
            let fts_per = fts_elapsed.as_secs_f64() * 1000.0 / fts_count as f64;
            results.push(BenchResult {
                name: "fts_search_100".to_string(),
                ops_per_sec: fts_ops,
                avg_ms: fts_per,
                iterations: fts_count,
            });
        }

        // Graph traversal benchmark (if index configured)
        if let Some(ref gi) = self.graph_index {
            // Create a chain of edges: id[0] -> id[1] -> id[2] -> ...
            let chain_len = 50.min(ids.len());
            for i in 0..chain_len.saturating_sub(1) {
                let _ = gi.relate(
                    ids[i].clone(),
                    "bench_next",
                    ids[i + 1].clone(),
                    Value::Object(Default::default()),
                );
            }
            if chain_len > 2 {
                // Depth-1 traversal
                let traverse_count = 100;
                let steps_d1 = crate::plugin::parse_path("->bench_next").unwrap_or_default();
                let start = std::time::Instant::now();
                for _ in 0..traverse_count {
                    let _ = gi.traverse(ids[0].clone(), &steps_d1)?;
                }
                let trav_elapsed = start.elapsed();
                let trav_ops = traverse_count as f64 / trav_elapsed.as_secs_f64();
                let trav_per = trav_elapsed.as_secs_f64() * 1000.0 / traverse_count as f64;
                results.push(BenchResult {
                    name: "graph_traverse_depth1".to_string(),
                    ops_per_sec: trav_ops,
                    avg_ms: trav_per,
                    iterations: traverse_count,
                });

                // Depth-3 traversal
                let steps_d3 = crate::plugin::parse_path("->bench_next->bench_next->bench_next")
                    .unwrap_or_default();
                let start = std::time::Instant::now();
                for _ in 0..traverse_count {
                    let _ = gi.traverse(ids[0].clone(), &steps_d3)?;
                }
                let trav_elapsed = start.elapsed();
                let trav_ops = traverse_count as f64 / trav_elapsed.as_secs_f64();
                let trav_per = trav_elapsed.as_secs_f64() * 1000.0 / traverse_count as f64;
                results.push(BenchResult {
                    name: "graph_traverse_depth3".to_string(),
                    ops_per_sec: trav_ops,
                    avg_ms: trav_per,
                    iterations: traverse_count,
                });
            }
        }

        // Clean up benchmark records (also cascades edges).
        for id in &ids {
            let _ = self.delete(id);
        }

        Ok(BenchReport {
            benchmarks: results,
            system: diagnostics::SystemInfo::current(),
        })
    }

    // ── Intelligent Database ──────────────────────────────

    /// Recall with multi-signal scoring and explanation.
    ///
    /// Combines vector similarity, recency decay, graph proximity, keyword overlap,
    /// temporal proximity, preference matching, and relevance feedback into a single
    /// ranked result set. Each result includes a score breakdown.
    ///
    /// This is the primary intelligent recall API — replaces simple `similar_to()`
    /// for agent memory use cases.
    pub fn recall(
        &self,
        query: &str,
        top_k: usize,
        config: Option<crate::scoring::RecallConfig>,
    ) -> Result<Vec<crate::scoring::RecallResult>> {
        self.recall_with_feedback(query, top_k, config, Some(&self.feedback_store))
    }

    /// Recall with multi-signal scoring, explanation, and optional feedback store.
    pub fn recall_with_feedback(
        &self,
        query: &str,
        top_k: usize,
        config: Option<crate::scoring::RecallConfig>,
        feedback_store: Option<&crate::feedback::FeedbackStore>,
    ) -> Result<Vec<crate::scoring::RecallResult>> {
        let timer = self.metrics.start_timer(OpType::Recall);

        // Respect caller-supplied `now` for deterministic testing; default already uses Utc::now()
        let cfg = config.unwrap_or_default();
        let now = cfg.now;
        let mut cfg = cfg;

        // Parse temporal expressions from the query
        let effective_query = if cfg.temporal_target.is_none() {
            if let Some((target, cleaned)) = crate::temporal::parse_temporal(query, &now) {
                cfg.temporal_target = Some(target);
                cleaned
            } else {
                query.to_string()
            }
        } else {
            query.to_string()
        };

        // Extract keywords if not already set
        if cfg.query_keywords.is_empty() {
            cfg.query_keywords = crate::scoring::extract_keywords(&effective_query);
        }

        // A fixed candidate pool, so the ranking does not depend on how many
        // results were asked for: recall(q, 10) is the first 10 of
        // recall(q, 25) for any top_k up to the pool. Graph proximity scores a
        // candidate by its links to the rest of the pool, so a pool that grew
        // with top_k lifted well-connected records over the answer at large k.
        let fetch_k = RECALL_CANDIDATE_POOL.max(top_k);
        // Step 1: Vector search when an embedder + vector index are available.
        // Fall back to other retrieval signals instead of erroring out.
        let query_vec = if let (Some(embedder), Some(vi)) =
            (self.embedder.as_ref(), self.vector_index.as_ref())
        {
            match embedder.embed_query(&effective_query) {
                Ok(query_vec) => {
                    let vector_results = self.recall_vector_hits(
                        vi.as_ref(),
                        &query_vec,
                        fetch_k.saturating_mul(2),
                    )?;
                    (Some(query_vec), vector_results)
                }
                // The embedder loads its model on first use, so a broken model
                // surfaces here: say so rather than quietly recalling without
                // vectors.
                Err(e) => {
                    eprintln!("axil: recall ran without vector search: {e}");
                    (None, Vec::new())
                }
            }
        } else {
            (None, Vec::new())
        };
        let (query_vec, vector_results) = query_vec;

        // Step 2: Compute FTS scores and merge FTS-only candidates into results
        // (runs even if vector is empty — FTS can provide standalone results)
        let fts_results = if let Some(ref fi) = self.fts_index {
            fi.search_text(&effective_query, fetch_k.saturating_mul(2))
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        // Early return only if both vector AND FTS found nothing
        if vector_results.is_empty() && fts_results.is_empty() {
            timer.finish();
            return Ok(Vec::new());
        }

        // RRF constant — standard value from Cormack et al. (2009).
        const RRF_K: f32 = 60.0;

        // Identifier-aware query classification. When the query is an exact
        // identifier (UUID / path / code symbol / hostname / long numeric id),
        // the FTS list gets a tilt below so an exact lexical match isn't diluted
        // by semantic neighbors. Natural-language queries classify as
        // NaturalLanguage and the tilt is exactly zero — fusion stays pure RRF.
        let query_class = crate::query_class::classify_query(&effective_query);

        let mut candidates: std::collections::HashMap<RecordId, RecallCandidate> =
            std::collections::HashMap::new();
        for (rank, (resolved, vec_score)) in vector_results.into_iter().enumerate() {
            let Some((source_id, source_record)) = resolved else {
                continue;
            };
            let rrf = 1.0 / (RRF_K + rank as f32);
            let entry = candidates
                .entry(source_id.clone())
                .or_insert_with(|| RecallCandidate {
                    record: source_record,
                    vector_score: vec_score,
                    fts_score: 0.0,
                    first_rank: rank,
                    rrf_score: 0.0,
                    fts_rank: None,
                });
            if vec_score > entry.vector_score {
                entry.vector_score = vec_score;
            }
            entry.first_rank = entry.first_rank.min(rank);
            entry.rrf_score += rrf;
        }
        for (rank, (rid, fts_score)) in fts_results.iter().enumerate() {
            let Some((source_id, source_record)) = self.resolve_recall_candidate(rid)? else {
                continue;
            };
            let rrf = 1.0 / (RRF_K + rank as f32);
            let entry = candidates
                .entry(source_id.clone())
                .or_insert_with(|| RecallCandidate {
                    record: source_record,
                    vector_score: 0.0,
                    fts_score: *fts_score,
                    first_rank: fetch_k + rank,
                    rrf_score: 0.0,
                    fts_rank: Some(rank),
                });
            if *fts_score > entry.fts_score {
                entry.fts_score = *fts_score;
            }
            entry.first_rank = entry.first_rank.min(fetch_k + rank);
            entry.rrf_score += rrf;
            // Keep the best (smallest) FTS rank when a record appears multiple
            // times after canonical resolution.
            entry.fts_rank = Some(match entry.fts_rank {
                Some(existing) => existing.min(rank),
                None => rank,
            });
        }

        if candidates.is_empty() {
            timer.finish();
            return Ok(Vec::new());
        }

        let candidate_vector_results: Vec<(RecordId, f32)> = candidates
            .iter()
            .map(|(rid, candidate)| (rid.clone(), candidate.vector_score))
            .collect();

        // Step 3: Compute graph proximity for the candidates linked to an
        // entity the query names. Without that evidence the signal only said
        // how well connected a record is, which lifted hubs over answers.
        let graph_scores: std::collections::HashMap<String, f32> =
            match self.graph_index.as_ref() {
                Some(gi) => {
                    let named = self.query_entity_ids(&effective_query);
                    compute_graph_proximity(gi.as_ref(), &candidate_vector_results, &named)
                }
                None => std::collections::HashMap::new(),
            };

        // Step 4: Compute feedback boosts from provided store
        let candidate_ids: Vec<RecordId> = candidates.keys().cloned().collect();
        let feedback_boosts: std::collections::HashMap<RecordId, f32> =
            if let (Some(fb_store), Some(query_vec)) = (feedback_store, query_vec.as_ref()) {
                fb_store.compute_boosts(&query_vec, &candidate_ids, &cfg.now)
            } else {
                std::collections::HashMap::new()
            };

        // Step 5: Score and rank all candidates
        // Pre-compute scope/confidence/importance filters.
        let has_scope_filter = !cfg.scope_filter.is_empty();
        let mut scored_results = Vec::new();
        let mut aggregated_candidates: Vec<(RecordId, RecallCandidate)> =
            candidates.into_iter().collect();
        aggregated_candidates.sort_by(|a, b| {
            a.1.first_rank
                .cmp(&b.1.first_rank)
                .then_with(|| a.0.cmp(&b.0))
        });
        for (rid, candidate) in aggregated_candidates {
            let record = candidate.record;
            // Scope filter — skip records outside requested scope(s).
            if has_scope_filter {
                let record_scope = record
                    .data
                    .get("_scope")
                    .and_then(|v| v.as_str())
                    .unwrap_or("project");
                if !cfg.scope_filter.iter().any(|s| s == record_scope) {
                    continue;
                }
            }

            // Confidence filter.
            if let Some(min_conf) = cfg.min_confidence {
                let conf = record
                    .data
                    .get("_confidence")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.5) as f32;
                if conf < min_conf {
                    continue;
                }
            }

            // Importance filter.
            if let Some(min_imp) = cfg.min_importance {
                let imp = crate::importance::get_importance(&record.data);
                if imp < min_imp {
                    continue;
                }
            }

            let fts_score = candidate.fts_score;
            let graph_score = graph_scores.get(rid.as_str()).copied().unwrap_or(0.0);
            let feedback_score = feedback_boosts.get(&rid).copied().unwrap_or(0.0);

            let signals = crate::scoring::SignalValues {
                vector_similarity: candidate.vector_score,
                keyword_match: fts_score,
                graph_proximity: graph_score,
                feedback_boost: feedback_score,
                preference_match: 0.0,
                activation: 0.0,
                rrf: candidate.rrf_score,
            };

            let (mut score, mut explanation) =
                crate::scoring::fuse_signals(&record, &signals, &cfg);

            // Identifier tilt: for exact-identifier queries only, add an extra
            // RRF term for the candidate's FTS rank computed with a *shrunk*
            // constant (RRF_K_FTS_IDENTIFIER ≪ 60). 1/(k+rank) grows fast as k
            // shrinks, so the top FTS hit gets a large bump while lower FTS ranks
            // fall off quickly — exactly the "exact match first" behavior the
            // task wants, without touching the vector/graph/recency signals. For
            // natural-language queries this branch never runs, so fusion is
            // byte-identical to pure RRF.
            if query_class.is_identifier() {
                if let Some(fr) = candidate.fts_rank {
                    // Shrunk FTS RRF constant — top FTS hit ≈ 0.10 here vs
                    // ≈0.017 at the default k=60, an ~6× tilt at rank 0.
                    const RRF_K_FTS_IDENTIFIER: f32 = 10.0;
                    let tilt = 1.0 / (RRF_K_FTS_IDENTIFIER + fr as f32);
                    score += tilt;
                    if let Some(relevance) = explanation.relevance.as_mut() {
                        *relevance += tilt;
                    }
                    explanation
                        .signals
                        .push(("fts_identifier_tilt".to_string(), tilt));
                }
            }

            explanation.query_class = Some(query_class.tag());

            scored_results.push(crate::scoring::RecallResult {
                record,
                score,
                explanation,
            });
        }

        // A query that names a span of time ("in March", "last 3 days")
        // keeps the candidates inside it, by when their event happened
        // (`event_time`, else the store time). When none are, the span is
        // set aside and relevance alone decides, as for a query without one.
        if let Some(range) = cfg.temporal_target.as_ref().and_then(|t| t.range) {
            let inside = |r: &crate::scoring::RecallResult| {
                range.contains(&crate::temporal::record_time(&r.record))
            };
            if scored_results.iter().any(inside) {
                scored_results.retain(inside);
            }
        }

        // Sort by fused score descending
        scored_results.sort_by(crate::scoring::RecallResult::rank_order);

        // Query-Time Chunk reranking (optional). Blends the best chunk cosine
        // into the scores of the most relevant candidates, then resorts.
        // Applied BEFORE truncation so a chunk match can promote a record that
        // was just outside top_k.
        if let (Some(qtc), Some(q_vec)) = (cfg.qtc.as_ref(), query_vec.as_ref()) {
            if let Some(embedder) = self.embedder.as_ref() {
                self.apply_query_time_chunks(
                    &mut scored_results,
                    q_vec,
                    embedder.as_ref(),
                    qtc,
                    &cfg,
                );
                scored_results.sort_by(crate::scoring::RecallResult::rank_order);
            }
        }

        // Collapse near-duplicate results so the scarce top_k
        // slots aren't spent on restatements of the same memory. Runs on the
        // full score-sorted candidate list (before truncation) so top_k
        // *distinct* results survive. Lexical SimHash — needs no vector index,
        // and catches cross-table near-dups the per-table insert-supersede
        // misses. Off by default (see DedupConfig); agent-facing paths opt in.
        if cfg.dedup.enabled {
            collapse_near_duplicates(&mut scored_results, &cfg.dedup);
        }

        // Completeness k-widening: widen when the kept set is far more
        // compressible than the post-dedup pool — a diverse cluster was cut.
        // Runs after dedup so it operates on distinct candidates, and before
        // truncation so it can recover a dropped cluster. One bounded
        // compression pass, single re-trim — cheap on the hot path.
        let mut effective_top_k = top_k;
        if cfg.dedup.completeness_widen {
            widen_k_for_completeness(&scored_results, &mut effective_top_k, &cfg.dedup);
        }

        // Truncate to the (possibly widened) top_k
        scored_results.truncate(effective_top_k);

        // Bump activation for returned results (lazy decay on read).
        if cfg.weights.activation > 0.0 {
            for result in &scored_results {
                let _ = self.bump_activation(&result.record, &cfg.activation_config);
            }
        }

        timer.finish();
        Ok(scored_results)
    }

    /// Mark a recall result as relevant (positive feedback).
    ///
    /// The feedback is stored and used to boost similar results in future queries.
    /// Requires that the query was embedded (pass the query embedding).
    /// Mark a recall result as relevant (positive feedback).
    ///
    /// Stores feedback in the internal `FeedbackStore` and uses it to
    /// boost similar results in future `recall()` queries.
    pub fn mark_relevant(&self, query_embedding: &[f32], record_id: &RecordId) -> Result<()> {
        if self.storage.get(record_id)?.is_none() {
            return Err(AxilError::NotFound(format!("record {record_id}")));
        }
        self.feedback_store
            .mark_relevant(query_embedding, record_id);
        Ok(())
    }

    /// Get the internal feedback store (for inspection/persistence).
    pub fn feedback_store(&self) -> &crate::feedback::FeedbackStore {
        &self.feedback_store
    }

    /// Lifecycle policy for a table (default policy when not configured).
    ///
    /// Resolved at build time from `[lifecycle.tables.<table>]` in the
    /// nearest `axil.toml`, or from [`AxilBuilder::with_lifecycle`].
    pub fn lifecycle_policy(&self, table: &str) -> crate::config::TableLifecycle {
        self.lifecycle.policy_for(table)
    }

    /// Problems found in the `[lifecycle]` section of the `axil.toml` this
    /// handle loaded — one message per malformed entry, each of which was
    /// resolved to the most protective policy
    /// ([`TableLifecycle::most_protective`](crate::config::TableLifecycle::most_protective)).
    /// Empty when the section is clean or the policy was set explicitly with
    /// [`AxilBuilder::with_lifecycle`].
    pub fn lifecycle_warnings(&self) -> &[String] {
        &self.lifecycle_warnings
    }

    /// Engines whose companion file exists but could not be attached at open
    /// (see [`AxilBuilder::with_degraded_engine`]). Non-empty means some
    /// retrieval paths are running without them, e.g. recall without vectors.
    pub fn degraded_engines(&self) -> &[crate::diagnostics::DegradedEngine] {
        &self.degraded_engines
    }

    /// The auto-supersede similarity threshold in effect for this handle.
    pub fn supersede_threshold(&self) -> f32 {
        self.supersede_threshold
    }

    /// Auto-supersede using a pre-computed embedding vector.
    ///
    /// Returns the number of existing records marked superseded. A normal
    /// insert discards this; [`crate::portable`] import uses it to report how
    /// many local records an import demoted.
    fn auto_supersede_with_vector(&self, new_record: &Record, vector: &[f32]) -> Result<usize> {
        // Append-only tables (experiment logs, audit trails) opt out entirely:
        // near-duplicate records there are distinct events, not revisions.
        if !self.lifecycle.policy_for(&new_record.table).supersede {
            return Ok(0);
        }

        let mut superseded = 0usize;
        let candidates = self.similar_to_vector(vector, 10)?;
        for (candidate, score) in &candidates {
            if *score < self.supersede_threshold {
                continue;
            }
            // Same-table, pin, recency and already-superseded rules are
            // enforced by the shared write path. Best-effort per candidate: one
            // failed write must not abort the others.
            if self
                .mark_superseded(&candidate.id, new_record, Some(*score))
                .unwrap_or(false)
            {
                superseded += 1;
            }
        }
        Ok(superseded)
    }

    /// Whether `old` may be marked superseded by `new`.
    ///
    /// The single rule set every writer that demotes a record obeys (see
    /// [`Axil::mark_superseded`]):
    ///
    /// - two distinct records in the **same table** — a record never retires
    ///   a fact in another table;
    /// - the table's lifecycle policy allows it (`[lifecycle.tables.<t>]
    ///   supersede = false` keeps every record live: near-duplicates in an
    ///   append-only table are distinct events, not revisions);
    /// - `old` is not pinned (pinned records are absolute);
    /// - `old` is not newer than `new` — a normal insert is always the newest
    ///   record, but import preserves source timestamps, and an imported record
    ///   must not demote a fresher local one;
    /// - `old` is not already superseded.
    pub fn can_supersede(&self, old: &Record, new: &Record) -> bool {
        old.id != new.id
            && old.table == new.table
            && self.lifecycle.policy_for(&old.table).supersede
            && !crate::importance::is_pinned(&old.data)
            && new.created_at >= old.created_at
            && !is_superseded_record(old)
    }

    /// Mark the record `old_id` superseded by `new_record` — the one write path
    /// for demoting a record.
    ///
    /// Re-reads `old_id` and applies [`Axil::can_supersede`]; if allowed, sets
    /// `_superseded: true` + `_superseded_by: <new id>`, links
    /// `new ->supersedes-> old` when a graph is attached (with `similarity` as
    /// an edge property when given), and records a `decision-superseded` event
    /// when the event log is on. Returns `Ok(true)` when the record was marked
    /// and `Ok(false)` when it does not exist or a rule refused.
    ///
    /// Core's insert-path auto-supersede, [`Axil::detect_conflicts`] and the
    /// brain pipeline all go through here; extensions that demote records
    /// should too, so the lifecycle policy and pin rules hold everywhere.
    pub fn mark_superseded(
        &self,
        old_id: &RecordId,
        new_record: &Record,
        similarity: Option<f32>,
    ) -> Result<bool> {
        let Some(old) = self.storage.get(old_id)? else {
            return Ok(false);
        };
        if !self.can_supersede(&old, new_record) {
            return Ok(false);
        }
        let mut data = old.data;
        if let Some(obj) = data.as_object_mut() {
            obj.insert("_superseded".to_string(), serde_json::json!(true));
            obj.insert(
                "_superseded_by".to_string(),
                serde_json::json!(new_record.id.to_string()),
            );
        }
        // Only `_`-prefixed markers change, so skip re-embedding.
        self.update_record(old_id, data, false)?;
        if self.has_graph_index() {
            let props = similarity.map(|s| serde_json::json!({ "similarity": s }));
            let _ = self.relate(
                &new_record.id,
                crate::util::edge_types::SUPERSEDES,
                old_id,
                props,
            );
        }
        Ok(true)
    }

    /// Auto-link a record by extracting entities and creating graph edges.
    ///
    /// Extracts entities from the record's text, creates entity nodes in the
    /// `_entities` table, and links via `→mentions→` edges. Also checks
    /// vector similarity against recent records for `→related_to→` edges.
    pub fn auto_link(
        &self,
        record_id: &RecordId,
        similarity_threshold: Option<f32>,
    ) -> Result<AutoLinkReport> {
        let gi = self.require_graph_index()?;
        let record = self
            .storage
            .get(record_id)?
            .ok_or_else(|| AxilError::NotFound(format!("record {record_id}")))?;

        let threshold = similarity_threshold.unwrap_or(0.85);
        let mut report = AutoLinkReport::default();

        // Step 1: Entity extraction (capped to prevent unbounded work)
        const MAX_AUTO_LINK_ENTITIES: usize = 50;
        let text = record_text_for_entity(&record);
        let mut entities = crate::entity::extract_entities_with(&text, self.entity_gazetteer());
        entities.truncate(MAX_AUTO_LINK_ENTITIES);
        report.entities_found = entities.len();

        use crate::util::edge_types;

        // File hint for provisional code-symbol canonical ids: pull a
        // single path-like value off the record so two records mentioning
        // the same symbol in different files don't collapse.
        let file_hint = pick_file_hint(&record.data);

        // Known entities, keyed by canonical_id, to avoid creating duplicates.
        let mut known_entities = self.known_entities_for(&entities, file_hint.as_deref())?;

        // Step 2: Create/find entity nodes and link via →mentions→
        for entity in &entities {
            let entity_id = self.find_or_create_entity_cached(
                entity,
                file_hint.as_deref(),
                &mut known_entities,
            )?;
            let edge_exists = gi
                .edges(
                    record_id.clone(),
                    Some(edge_types::MENTIONS),
                    Direction::Out,
                )
                .unwrap_or_default()
                .iter()
                .any(|e| e.to == entity_id);

            if !edge_exists {
                gi.relate(
                    record_id.clone(),
                    edge_types::MENTIONS,
                    entity_id,
                    serde_json::json!({"entity_type": entity.entity_type, "strength": 1.0}),
                )?;
                report.edges_created += 1;
            }
        }

        // Step 3: Similarity-based linking against recent records
        if let (Some(ref vi), Some(ref embedder)) = (&self.vector_index, &self.embedder) {
            if let Ok(vec) = embedder.embed(&text) {
                let similar_records = vi.search(&vec, 20)?;
                for (sim_rid, sim_score) in &similar_records {
                    if sim_rid == record_id || *sim_score < threshold {
                        continue;
                    }
                    if let Some(sim_record) = self.storage.get(sim_rid)? {
                        // Only link records in different sessions/tables
                        if sim_record.table != record.table
                            || (record.created_at - sim_record.created_at)
                                .num_hours()
                                .abs()
                                > 1
                        {
                            let edge_exists = gi
                                .edges(
                                    record_id.clone(),
                                    Some(edge_types::RELATED_TO),
                                    Direction::Out,
                                )
                                .unwrap_or_default()
                                .iter()
                                .any(|e| e.to == *sim_rid);

                            if !edge_exists {
                                gi.relate(
                                    record_id.clone(),
                                    edge_types::RELATED_TO,
                                    sim_rid.clone(),
                                    serde_json::json!({"strength": sim_score}),
                                )?;
                                report.similarity_links += 1;
                            }
                        }
                    }
                }
            }
        }

        Ok(report)
    }

    /// Public accessor for the attached graph index, if any.
    /// `scip` uses this to emit SCIP-grounded edges without going
    /// through the Rust query builder — ingest is high-volume and needs
    /// direct edge writes.
    pub fn graph_index_ref(&self) -> Option<&dyn GraphIndex> {
        self.graph_index.as_deref()
    }

    /// Register an alias mapping `alias_name → canonical_id` in the given
    /// scope. Idempotent: a second call with the same tuple is a no-op.
    ///
    /// `scope` examples: `"global"`, `"lang:rust"`, `"file:src/auth.rs"`,
    /// `"crate:axil-core"`. The resolver walks scopes narrowest-first.
    ///
    /// Stored in `_scip_aliases` (separate from `memory`'s
    /// `_entity_aliases`, which uses a different `{entity, alias}` schema).
    pub fn register_entity_alias(
        &self,
        alias_name: &str,
        scope: &str,
        canonical_id: &str,
    ) -> Result<RecordId> {
        let existing = self.storage.list(SCIP_ALIAS_TABLE, usize::MAX, 0)?;
        for r in &existing {
            let a = r.data.get("alias").and_then(|v| v.as_str());
            let s = r.data.get("scope").and_then(|v| v.as_str());
            let c = r.data.get("canonical_id").and_then(|v| v.as_str());
            if a == Some(alias_name) && s == Some(scope) && c == Some(canonical_id) {
                return Ok(r.id.clone());
            }
        }
        let rec = self.insert(
            SCIP_ALIAS_TABLE,
            serde_json::json!({
                "alias": alias_name,
                "scope": scope,
                "canonical_id": canonical_id,
            }),
        )?;
        Ok(rec.id)
    }

    /// Resolve a display name to a canonical entity id, walking the provided
    /// scopes narrowest-first. Returns `None` if no alias matches in any
    /// scope. The caller is responsible for any `natural_canonical_id`
    /// fallback — this function consults the alias table only.
    pub fn resolve_entity_alias(
        &self,
        alias_name: &str,
        scopes: &[&str],
    ) -> Result<Option<String>> {
        let rows = self.storage.list(SCIP_ALIAS_TABLE, usize::MAX, 0)?;
        for scope in scopes {
            for r in &rows {
                let a = r.data.get("alias").and_then(|v| v.as_str());
                let s = r.data.get("scope").and_then(|v| v.as_str());
                let c = r.data.get("canonical_id").and_then(|v| v.as_str());
                if a == Some(alias_name) && s == Some(*scope) {
                    if let Some(canonical) = c {
                        return Ok(Some(canonical.to_string()));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Explicit entity merge: move all aliases and inbound edges from
    /// `from_canonical_id` to `to_canonical_id`, then mark the source
    /// entity row as merged. Never called silently — only via
    /// `axil entity merge`.
    pub fn merge_entities(&self, from_canonical_id: &str, to_canonical_id: &str) -> Result<usize> {
        if from_canonical_id == to_canonical_id {
            return Ok(0);
        }
        let rows = self.storage.list("_entities", usize::MAX, 0)?;
        let from_row = rows.iter().find(|r| {
            r.data.get("canonical_id").and_then(|v| v.as_str()) == Some(from_canonical_id)
        });
        let to_row = rows
            .iter()
            .find(|r| r.data.get("canonical_id").and_then(|v| v.as_str()) == Some(to_canonical_id));
        let (Some(from_row), Some(to_row)) = (from_row, to_row) else {
            return Err(AxilError::NotFound(format!(
                "entity merge: canonical_id not found: from={from_canonical_id}, to={to_canonical_id}"
            )));
        };

        let mut moved = 0usize;

        let aliases = self.storage.list(SCIP_ALIAS_TABLE, usize::MAX, 0)?;
        for r in &aliases {
            if r.data.get("canonical_id").and_then(|v| v.as_str()) == Some(from_canonical_id) {
                let mut new_data = r.data.clone();
                if let Value::Object(map) = &mut new_data {
                    map.insert(
                        "canonical_id".to_string(),
                        Value::String(to_canonical_id.to_string()),
                    );
                }
                self.storage.update(&r.id, new_data)?;
                moved += 1;
            }
        }

        // Re-relate edges from the source onto the target, then delete the
        // originals so the from-row leaves no graph footprint. Skipping
        // `unrelate` is what "move" is — if it fails, the source stays
        // connected and traversals can still reach the merged-away node.
        if let Some(ref gi) = self.graph_index {
            let incoming = gi.edges(from_row.id.clone(), None, Direction::In)?;
            for edge in incoming {
                // Don't carry self-edges (from == from_row, to == from_row) forward.
                if edge.from == from_row.id {
                    gi.unrelate(&edge.id)?;
                    continue;
                }
                gi.relate(
                    edge.from.clone(),
                    &edge.edge_type,
                    to_row.id.clone(),
                    edge.properties.clone(),
                )?;
                gi.unrelate(&edge.id)?;
                moved += 1;
            }
            let outgoing = gi.edges(from_row.id.clone(), None, Direction::Out)?;
            for edge in outgoing {
                gi.relate(
                    to_row.id.clone(),
                    &edge.edge_type,
                    edge.to.clone(),
                    edge.properties.clone(),
                )?;
                gi.unrelate(&edge.id)?;
                moved += 1;
            }
        }

        // Tombstone the source entity row.
        let mut tombstone = from_row.data.clone();
        if let Value::Object(map) = &mut tombstone {
            map.insert(
                "_merged_into".to_string(),
                Value::String(to_canonical_id.to_string()),
            );
        }
        self.storage.update(&from_row.id, tombstone)?;

        Ok(moved)
    }

    fn entities_table_nonempty(&self) -> bool {
        self.storage
            .count("_entities")
            .map(|c| c > 0)
            .unwrap_or(false)
    }

    fn entity_migration_done(&self) -> bool {
        self.storage
            .list("_axil_migrations", usize::MAX, 0)
            .map(|rows| {
                rows.iter().any(|r| {
                    r.data.get("name").and_then(|v| v.as_str()) == Some(ENTITY_MIGRATION_MARKER)
                })
            })
            .unwrap_or(false)
    }

    fn mark_entity_migration_done(&self) -> Result<()> {
        self.insert(
            "_axil_migrations",
            serde_json::json!({
                "name": ENTITY_MIGRATION_MARKER,
                "completed_at": chrono::Utc::now().to_rfc3339(),
            }),
        )?;
        Ok(())
    }

    /// Backfill `_entities.canonical_id` for pre-Phase-13 rows.
    ///
    /// Idempotent — only touches rows missing the field. Returns `Err` if
    /// any row write fails so the caller can avoid marking the migration
    /// complete on a partial backfill.
    pub(crate) fn migrate_entity_canonical_id(&self) -> Result<usize> {
        let mut updated = 0usize;
        let rows = match self.storage.list("_entities", usize::MAX, 0) {
            Ok(r) => r,
            Err(_) => return Ok(0),
        };
        for row in rows {
            if row.data.get("canonical_id").is_some() {
                continue;
            }
            let Some(name) = row.data.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let mut new_data = row.data.clone();
            if let Value::Object(map) = &mut new_data {
                map.insert(
                    "canonical_id".to_string(),
                    Value::String(crate::entity::natural_canonical_id(name)),
                );
            }
            self.storage.update(&row.id, new_data)?;
            updated += 1;
        }
        Ok(updated)
    }

    /// The existing `_entities` rows `auto_link` may resolve `entities` to,
    /// keyed by canonical_id.
    ///
    /// With the entity key index built this holds only the extracted
    /// entities' own keys, fetched by point lookup; otherwise (a read-only
    /// handle on a store without the index, an encrypted store, a failed
    /// build) it is the full map from a scan. The two agree on every key the
    /// caller asks about, which are the only keys it reads before inserting
    /// its own.
    ///
    /// A missing or stale index is built here, on a writable handle, rather
    /// than when the database opens: this call would otherwise pay the full
    /// scan, so the build replaces a cost the insert already had instead of
    /// adding one to commands that never resolve entities. Only inserts reach
    /// this, so lookups (the hooks' among them) never write.
    fn known_entities_for(
        &self,
        entities: &[crate::entity::Entity],
        file_hint: Option<&str>,
    ) -> Result<std::collections::HashMap<String, RecordId>> {
        if entities.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let keys: Vec<String> = entities
            .iter()
            .map(|e| entity_canonical_id(e, file_hint))
            .collect();
        let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let built = match self.storage.lookup_entity_keys(&key_refs)? {
            crate::storage::EntityKeyLookup::Found(found) => return Ok(found),
            _ if self.storage.is_read_only() => false,
            crate::storage::EntityKeyLookup::Unavailable => {
                matches!(self.storage.ensure_entity_key_index(), Ok(true))
            }
            // Repaired here rather than deferred to a later heal: the answer
            // needs every row decoded now anyway, and the repair decodes them
            // once and writes only what the other writer changed, so later
            // inserts go back to point lookups. `rebuild` rather than
            // `ensure`, because a lookup that met a rewritten row leaves the
            // list's fingerprint, and so the status, looking current.
            crate::storage::EntityKeyLookup::Stale => {
                self.storage.rebuild_entity_key_index().is_ok()
            }
        };
        // A failed build is not an error here: the scan below reads the same
        // rows and reports whatever stopped the build.
        if built {
            if let Some(found) = self.storage.lookup_entity_keys(&key_refs)?.into_found() {
                return Ok(found);
            }
        }
        self.scan_entity_keys()
    }

    /// Every `_entities` row keyed by canonical_id, from a full scan.
    /// Pre-migration rows synthesize the key from `name` so lookups still
    /// hit; when rows share a key the one listed last wins.
    fn scan_entity_keys(&self) -> Result<std::collections::HashMap<String, RecordId>> {
        Ok(self
            .storage
            .list("_entities", usize::MAX, 0)?
            .into_iter()
            .filter_map(|r| {
                let canonical = r
                    .data
                    .get("canonical_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        r.data
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                    })?;
                Some((canonical, r.id))
            })
            .collect())
    }

    /// Find an existing entity node or create a new one, using an in-memory cache.
    ///
    /// Entities are keyed by `canonical_id`, not by `name` — code symbols
    /// with identical display names (e.g. `login` in Rust and Python) get
    /// distinct ids so they cannot silently merge. Natural-language
    /// entities use `canonical_id = name`.
    ///
    /// `file_hint` scopes provisional code-symbol ids so two files
    /// mentioning `login` produce distinct provisional rows until SCIP
    /// ingest grounds them.
    fn find_or_create_entity_cached(
        &self,
        entity: &crate::entity::Entity,
        file_hint: Option<&str>,
        cache: &mut std::collections::HashMap<String, RecordId>,
    ) -> Result<RecordId> {
        let canonical_id = entity_canonical_id(entity, file_hint);

        // Check cache first (keyed by canonical_id, not display name).
        if let Some(id) = cache.get(&canonical_id) {
            return Ok(id.clone());
        }

        let record = self.insert(
            "_entities",
            serde_json::json!({
                "name": entity.name,
                "canonical_id": canonical_id,
                "entity_type": entity.entity_type,
                "source_text": entity.source_text,
            }),
        )?;
        cache.insert(canonical_id, record.id.clone());
        Ok(record.id)
    }

    /// Detect contradictions and superseding for a newly inserted record.
    ///
    /// Checks vector similarity against existing, live (not superseded)
    /// records in the same table. Returns conflicts found and creates graph
    /// edges for them. A supersede goes through [`Axil::mark_superseded`]; when
    /// its rules refuse (an append-only table, a pinned record) the conflict is
    /// surfaced as a contradiction for review instead — never a silent
    /// demotion.
    pub fn detect_conflicts(
        &self,
        record_id: &RecordId,
    ) -> Result<Vec<crate::consolidation::ConflictResult>> {
        let record = self
            .storage
            .get(record_id)?
            .ok_or_else(|| AxilError::NotFound(format!("record {record_id}")))?;

        let mut conflicts = Vec::new();
        for (existing, sim_score) in &self.supersede_candidates(&record, 10)? {
            let sim_rid = &existing.id;
            let mut result = crate::consolidation::judge_conflict(&record, existing, *sim_score);
            if matches!(
                result,
                crate::consolidation::ConflictResult::Supersedes { .. }
            ) && !self.mark_superseded(sim_rid, &record, Some(*sim_score))?
            {
                result = crate::consolidation::ConflictResult::Contradicts {
                    existing_record_id: sim_rid.clone(),
                    similarity: *sim_score,
                };
            }
            match &result {
                crate::consolidation::ConflictResult::Supersedes { .. } => {
                    conflicts.push(result);
                }
                crate::consolidation::ConflictResult::Contradicts { .. } => {
                    if let Some(ref gi) = self.graph_index {
                        gi.relate(
                            record_id.clone(),
                            crate::util::edge_types::CONTRADICTS,
                            sim_rid.clone(),
                            serde_json::json!({"similarity": sim_score}),
                        )?;
                    }
                    conflicts.push(result);
                }
                crate::consolidation::ConflictResult::Novel => {}
            }
        }

        Ok(conflicts)
    }

    /// Live records in `record`'s table that it may have replaced: up to
    /// `limit` of the most similar by embedding, with cosine at least
    /// [`crate::consolidation::SUPERSEDE_CANDIDATE_FLOOR`], most similar first.
    ///
    /// Similarity only nominates. Deciding whether a candidate really was
    /// replaced is a judge's job ([`crate::consolidation::judge_conflict`]
    /// today), because a real update and a same-topic record that still holds
    /// score alike.
    pub fn supersede_candidates(
        &self,
        record: &Record,
        limit: usize,
    ) -> Result<Vec<(Record, f32)>> {
        let vi = self.require_vector_index()?;
        let embedder = self.require_embedder()?;
        let query_vec = embedder.embed(&record_text_for_entity(record))?;
        // Over-fetch: other tables and superseded records are filtered out.
        let similar = vi.search(&query_vec, limit.saturating_mul(4).max(20))?;
        let mut candidates = Vec::new();
        for (rid, score) in similar {
            if candidates.len() == limit {
                break;
            }
            if rid == record.id || score < crate::consolidation::SUPERSEDE_CANDIDATE_FLOOR {
                continue;
            }
            let Some(existing) = self.storage.get(&rid)? else {
                continue;
            };
            // Conflicts are between live claims in the same table; a
            // superseded record is history, not a competing claim.
            if existing.table != record.table || is_superseded_record(&existing) {
                continue;
            }
            candidates.push((existing, score));
        }
        Ok(candidates)
    }

    /// Consolidate facts about an entity.
    ///
    /// Finds all records mentioning the given entity, groups them by conflict
    /// relationships, and produces a consolidated summary. The summary is
    /// stored as a new record in the `_consolidated` table.
    pub fn consolidate_entity(
        &self,
        entity_name: &str,
    ) -> Result<Option<crate::consolidation::ConsolidatedFact>> {
        // Find entity node
        let entities = self.storage.list("_entities", usize::MAX, 0)?;
        let entity_record = entities
            .iter()
            .find(|r| r.data.get("name").and_then(|v| v.as_str()) == Some(entity_name));

        let entity_id = match entity_record {
            Some(r) => r.id.clone(),
            None => return Ok(None),
        };

        // Find records that mention this entity
        let gi = self.require_graph_index()?;
        use crate::util::edge_types;
        let mentioning_ids = gi.neighbors(entity_id, Some(edge_types::MENTIONS), Direction::In)?;

        if mentioning_ids.is_empty() {
            return Ok(None);
        }

        // Resolve records and check for conflicts
        let mut facts = Vec::new();
        for rid in &mentioning_ids {
            if let Some(record) = self.storage.get(rid)? {
                let supersede_edges = gi
                    .edges(rid.clone(), Some(edge_types::SUPERSEDES), Direction::Out)
                    .unwrap_or_default();
                let contradict_edges = gi
                    .edges(rid.clone(), Some(edge_types::CONTRADICTS), Direction::Out)
                    .unwrap_or_default();

                let conflict = if !supersede_edges.is_empty() {
                    let sim = supersede_edges[0]
                        .properties
                        .get("similarity")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.95) as f32;
                    crate::consolidation::ConflictResult::Supersedes {
                        old_record_id: supersede_edges[0].to.clone(),
                        similarity: sim,
                    }
                } else if !contradict_edges.is_empty() {
                    let sim = contradict_edges[0]
                        .properties
                        .get("similarity")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.93) as f32;
                    crate::consolidation::ConflictResult::Contradicts {
                        existing_record_id: contradict_edges[0].to.clone(),
                        similarity: sim,
                    }
                } else {
                    crate::consolidation::ConflictResult::Novel
                };

                facts.push((record, conflict));
            }
        }

        let consolidated = crate::consolidation::consolidate_facts(entity_name, &facts);

        // Store consolidated record and create edges back to sources.
        // Remove any previous consolidation for this entity first to avoid duplicates.
        if let Some(ref cf) = consolidated {
            // Delete previous consolidated records for this entity.
            if let Ok(existing) = self.storage.list("_consolidated", usize::MAX, 0) {
                for old in &existing {
                    if old.data.get("entity").and_then(|v| v.as_str()) == Some(entity_name) {
                        // Remove old consolidated_into edges pointing to this record.
                        if self.has_graph_index() {
                            if let Ok(edges) = self.edges(
                                &old.id,
                                Some(crate::util::edge_types::CONSOLIDATED_INTO),
                                Direction::In,
                            ) {
                                for edge in &edges {
                                    let _ = self.unrelate(&edge.id);
                                }
                            }
                        }
                        let _ = self.delete(&old.id);
                    }
                }
            }

            if let Ok(summary_record) = self.insert(
                "_consolidated",
                serde_json::json!({
                    "entity": cf.entity,
                    "summary": cf.summary,
                    "source_count": cf.source_ids.len(),
                    "latest_at": cf.latest_at.to_rfc3339(),
                }),
            ) {
                if self.has_graph_index() {
                    for source_id in &cf.source_ids {
                        if let Err(e) = self.relate(
                            source_id,
                            crate::util::edge_types::CONSOLIDATED_INTO,
                            &summary_record.id,
                            None,
                        ) {
                            crate::diagln!("warning: failed to link source to consolidated: {e}");
                        }
                    }
                }
            }
        }

        Ok(consolidated)
    }

    /// Get entity history — show how facts about an entity evolved over time.
    pub fn entity_history(&self, entity_name: &str) -> Result<Vec<(Record, String)>> {
        // Find entity node
        let entities = self.storage.list("_entities", usize::MAX, 0)?;
        let entity_record = entities
            .iter()
            .find(|r| r.data.get("name").and_then(|v| v.as_str()) == Some(entity_name));

        let entity_id = match entity_record {
            Some(r) => r.id.clone(),
            None => return Ok(Vec::new()),
        };

        // Find mentioning records
        let gi = self.require_graph_index()?;
        let mentioning_ids = gi.neighbors(
            entity_id,
            Some(crate::util::edge_types::MENTIONS),
            Direction::In,
        )?;

        let mut history = Vec::new();
        for rid in &mentioning_ids {
            if let Some(record) = self.storage.get(rid)? {
                // Determine status from data (where detect_conflicts persists it)
                let status =
                    if record.data.get("_superseded").and_then(|v| v.as_bool()) == Some(true) {
                        "superseded".to_string()
                    } else {
                        "current".to_string()
                    };
                history.push((record, status));
            }
        }

        // Sort by creation time
        history.sort_by(|a, b| a.0.created_at.cmp(&b.0.created_at));
        Ok(history)
    }

    /// Warm up the database: rebuild indexes and pre-compute popular recalls.
    pub fn warm_up(&self) -> Result<WarmUpReport> {
        let mut report = WarmUpReport::default();

        // Rebuild vector index if needed
        if let Some(ref vi) = self.vector_index {
            let deleted = vi.deleted_count();
            if deleted > 0 {
                report.vector_rebuilt = vi.rebuild().is_ok();
            }
        }

        report.warmed_up = true;
        Ok(report)
    }

    /// Load now what the first commands would otherwise load on use: the
    /// embedding model, through one embed, and the graph's query backend.
    /// For a process that keeps the database open across many commands
    /// ([`Axil::warm_up`] does neither). Each part reports its own outcome.
    pub fn prewarm(&self) -> PrewarmReport {
        let embedder = self.embedder.as_ref().map(|embedder| {
            embedder
                .embed_query("warm")
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        let graph = self.graph_index.as_ref().map(|graph| {
            // A failure is kept in the graph's state, reported below.
            let _ = graph.ensure_loaded();
            graph.load_state()
        });
        PrewarmReport { embedder, graph }
    }

    /// How far the graph's query backend has settled (see
    /// [`GraphIndex::load_state`](crate::plugin::GraphIndex::load_state)),
    /// without settling it. `None` without a graph.
    pub fn graph_load_state(&self) -> Option<crate::plugin::GraphState> {
        self.graph_index.as_ref().map(|graph| graph.load_state())
    }

    /// Get the embedder reference (for external use like feedback).
    pub fn embedder(&self) -> Option<&dyn crate::plugin::TextEmbedder> {
        self.embedder.as_ref().map(|a| a.as_ref())
    }

    /// How many write transactions this handle has begun on the core file. One
    /// that watches the file for what others write can tell this handle's own
    /// writes by it: a recall writes too, to keep vectors or log a slow query.
    pub fn writes_begun(&self) -> u64 {
        self.storage.writes_begun()
    }

    /// The embedder's model, to go on using it once this handle is closed. The
    /// embedder itself may be the vector engine, which would keep the vector
    /// store open. `None` without an embedder, or with one that can't be had
    /// apart ([`TextEmbedder::detached`]).
    pub fn detached_embedder(&self) -> Option<Arc<dyn TextEmbedder>> {
        self.embedder.as_ref()?.detached()
    }

    /// Get the storage reference (for advanced queries).
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Read change-data-capture events from the durable `_changelog` tape, in
    /// commit order, for changes strictly after `cursor` (a ULID `change_id`).
    ///
    /// Pass `None` to read from the oldest retained entry. The `change_id` of
    /// the last returned entry is the cursor for the next pull. Only available
    /// with the off-by-default `cdc` feature; without it there is no tape.
    #[cfg(feature = "cdc")]
    pub fn changes_since(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Vec<crate::storage::ChangeEntry>> {
        self.storage.changes_since(cursor, limit)
    }

    /// Enable or disable full-body (`before`/`after`) capture on the CDC tape.
    /// Id-only capture is the default; value capture roughly doubles write cost.
    #[cfg(feature = "cdc")]
    pub fn set_cdc_capture_values(&self, enabled: bool) {
        self.storage.set_cdc_capture_values(enabled);
    }

    /// Enable or disable the durable semantic event log.
    ///
    /// Off by default even with the `event-log` feature compiled in: the tape is
    /// a write-amplifier (an extra committed write per allowlisted event), so the
    /// caller opts in — here, or with `[healing] event_log = true` in the
    /// `axil.toml` the handle was built from (this setter overrides it). When
    /// off, the capture hook is a single relaxed atomic load and never touches
    /// storage.
    #[cfg(feature = "event-log")]
    pub fn set_event_log_enabled(&self, enabled: bool) {
        self.event_log_enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the semantic event log is currently capturing.
    #[cfg(feature = "event-log")]
    pub fn event_log_enabled(&self) -> bool {
        self.event_log_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Capture a committed write as a semantic event when it matches the curated
    /// allowlist. No-op unless the event log is enabled.
    ///
    /// Called from `insert` / `update` *after* the storage write commits, so it
    /// only ever records facts that are already durable. `previous` is the
    /// record as it was before the write (`None` for an insert): events are
    /// classified on the transition, so re-writing an already-fixed error or
    /// already-superseded decision does not log it again. Captures allowlisted
    /// `_`-prefixed events (belief revisions, checkpoint writes) that the
    /// per-record audit log deliberately skips. Best-effort: a failed append
    /// never fails the originating write.
    #[cfg(feature = "event-log")]
    fn capture_semantic_event(&self, op: &str, previous: Option<&Record>, record: &Record) {
        if !self.event_log_enabled() {
            return;
        }
        let Some(kind) = crate::event_log::classify_transition(op, previous, record) else {
            return;
        };
        let cursor = self.event_cursor.next();
        let event = crate::event_log::SemanticEvent {
            cursor: cursor.clone(),
            kind: kind.to_string(),
            op: op.to_string(),
            table: record.table.clone(),
            record_id: record.id.to_string(),
            agent_id: crate::event_log::agent_id_of(record),
        };
        if let Ok(bytes) = serde_json::to_vec(&event) {
            let _ = self.storage.append_event(&cursor, &bytes);
        }
    }

    /// Pull committed semantic events strictly after `cursor`, oldest first.
    ///
    /// This is the engine behind the `recall_delta` MCP tool: a second agent
    /// passes the last cursor it saw and gets back what changed since — belief
    /// revisions, decision supersessions, error fixes, checkpoint writes — under
    /// a monotonic ULID order it can resume from. Pass `None` to read from the
    /// oldest retained event.
    ///
    /// `exclude_agent` drops events whose `agent_id` matches (e.g. "skip my own
    /// writes"). This is an ergonomic filter over **committed facts only** — it
    /// does not read record bodies and does not relax cross-agent session
    /// isolation; an agent still resolves a returned `record_id` through the
    /// normal access path. Only available with the `event-log` feature.
    ///
    /// To page through the tape, use [`Axil::recall_delta_page`]: its
    /// `next_cursor` advances past events `exclude_agent` filtered out, which
    /// the last returned event's cursor does not.
    #[cfg(feature = "event-log")]
    pub fn recall_delta(
        &self,
        cursor: Option<&str>,
        exclude_agent: Option<&str>,
        limit: usize,
    ) -> Result<Vec<crate::event_log::SemanticEvent>> {
        self.recall_delta_page(cursor, exclude_agent, limit)
            .map(|page| page.events)
    }

    /// [`Axil::recall_delta`] plus the cursor to resume from.
    ///
    /// Scans forward from `cursor` until `limit` events pass the filter or the
    /// tape ends (bounded per call; a page may come back short or even empty
    /// with a `next_cursor` that has moved — call again from it). The returned
    /// `next_cursor` is the last entry scanned, so a long run of excluded events
    /// (another agent's burst of writes) is consumed once instead of being
    /// rescanned on every pull.
    #[cfg(feature = "event-log")]
    pub fn recall_delta_page(
        &self,
        cursor: Option<&str>,
        exclude_agent: Option<&str>,
        limit: usize,
    ) -> Result<crate::event_log::DeltaPage> {
        // Upper bound on entries examined per call, so one pull over a huge
        // filtered-out run stays cheap; `next_cursor` makes the rest resumable.
        const MAX_SCAN: usize = 10_000;
        let batch = limit.clamp(64, 1_000);
        let mut page = crate::event_log::DeltaPage::default();
        let mut scanned = 0usize;
        while page.events.len() < limit && scanned < MAX_SCAN {
            let from = page.next_cursor.as_deref().or(cursor);
            let raw = self.storage.events_since_keyed(from, batch)?;
            let exhausted = raw.len() < batch;
            for (key, bytes) in raw {
                scanned += 1;
                page.next_cursor = Some(key);
                let Ok(event) = serde_json::from_slice::<crate::event_log::SemanticEvent>(&bytes)
                else {
                    continue;
                };
                if exclude_agent.is_some() && event.agent_id.as_deref() == exclude_agent {
                    continue;
                }
                page.events.push(event);
                if page.events.len() >= limit {
                    break;
                }
            }
            if exhausted {
                break;
            }
        }
        Ok(page)
    }

    /// Trim the semantic event log to at most `max` retained entries (oldest
    /// evicted). Driven off the write path by the maintenance thread so an
    /// always-on event log can't grow the core file unboundedly.
    #[cfg(feature = "event-log")]
    pub fn trim_event_log(&self, max: usize) -> Result<()> {
        self.storage.trim_event_log(max)
    }

    /// Number of retained entries on the semantic event log tape.
    #[cfg(feature = "event-log")]
    pub fn event_log_len(&self) -> Result<usize> {
        self.storage.event_log_len()
    }

    /// Append one `insert` audit-log entry per record. Mirrors what
    /// `Axil::insert` does inside the per-record path so bulk-import
    /// flows (e.g. SCIP ingest) keep the audit trail complete without
    /// reaching into the private `audit` helper.
    pub fn audit_inserts(&self, records: &[Record]) {
        if !self
            .audit_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        // Unlike the per-record `audit()`, this deliberately records the
        // `_`-prefixed rows a bulk import created (`_entities`,
        // `_scip_aliases`) — surfacing bulk imports in `axil audit-log`
        // so it has no "SCIP-shaped hole" is exactly this method's job.
        let records = records.iter().map(|r| (&r.id, r.table.as_str()));
        self.write_audit_entries("insert", records);
    }

    /// Append one `delete` audit-log entry for each of these rows of `table`:
    /// what a bulk import removes again of the rows it had
    /// [`Axil::audit_inserts`] record.
    pub fn audit_deletes(&self, table: &str, ids: &[RecordId]) {
        if !self
            .audit_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        self.write_audit_entries("delete", ids.iter().map(|id| (id, table)));
    }

    /// Atlas publish: every `_entities` row with a
    /// non-empty, non-provisional canonical_id flows to the workspace
    /// control plane so cross-project recall can resolve "who has this
    /// entity" without fan-out. Publisher contract is best-effort +
    /// non-blocking; failure never affects the caller.
    ///
    /// Public so bulk-import paths (e.g. SCIP ingest) that bypass the
    /// per-record `insert` flow keep Atlas in the loop without
    /// reimplementing the prefix filter — single source of truth.
    pub fn publish_canonical_for_record(&self, record: &Record) {
        let Some(publisher) = self.canonical_publisher.as_ref() else {
            return;
        };
        if record.table != "_entities" {
            return;
        }
        let Some(canonical) = record.data.get("canonical_id").and_then(|v| v.as_str()) else {
            return;
        };
        if canonical.is_empty() || canonical.starts_with("provisional:") {
            return;
        }
        publisher.publish(canonical);
    }

    /// Apply `read` and/or `write` consent scopes to a single record.
    ///
    /// Passing `None` for an axis leaves it untouched. Returns the updated
    /// record. A row is appended to `_consent_log` regardless of the
    /// general `audit_log` toggle so compliance trails survive even when
    /// regular auditing is off.
    pub fn set_record_consent(
        &self,
        id: &RecordId,
        read: Option<Value>,
        write: Option<Value>,
    ) -> Result<Record> {
        let mut existing = self
            .storage
            .get(id)?
            .ok_or_else(|| AxilError::NotFound(format!("record {id}")))?;
        existing.set_consent(read, write);
        let updated = self.storage.set_metadata(id, existing.metadata.clone())?;
        self.audit("consent_set", id, &updated.table);
        self.storage.insert(&Record::new(
            "_consent_log",
            serde_json::json!({
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "record_id": id.to_string(),
                "table": updated.table,
                "read_consent": updated.read_consent_raw(),
                "write_consent": updated.write_consent_raw(),
            }),
        ))?;
        Ok(updated)
    }

    /// Read back consent scopes as JSON (always returns concrete values,
    /// substituting the default scope when unset).
    pub fn get_record_consent(&self, id: &RecordId) -> Result<(Value, Value)> {
        let record = self
            .storage
            .get(id)?
            .ok_or_else(|| AxilError::NotFound(format!("record {id}")))?;
        Ok((record.read_consent_raw(), record.write_consent_raw()))
    }

    /// Set a table-level default consent scope. Stored in the internal
    /// `_axil_consent_defaults` table and keyed by table name. Records
    /// inserted with no explicit consent inherit these defaults.
    pub fn set_consent_default(
        &self,
        table: &str,
        read: Option<Value>,
        write: Option<Value>,
    ) -> Result<()> {
        // Load any prior row first: an update that supplies only one axis
        // (`--read` or `--write`) must preserve the other rather than
        // silently dropping it when the row is rebuilt.
        let existing = self
            .storage
            .list("_axil_consent_defaults", usize::MAX, 0)
            .unwrap_or_default();
        let prior = existing
            .iter()
            .find(|row| row.data.get("table").and_then(|v| v.as_str()) == Some(table));

        let mut entry = serde_json::json!({
            "table": table,
            "updated_at": chrono::Utc::now().to_rfc3339(),
        });
        if let Some(r) = read.or_else(|| prior.and_then(|p| p.data.get("read").cloned())) {
            entry["read"] = r;
        }
        if let Some(w) = write.or_else(|| prior.and_then(|p| p.data.get("write").cloned())) {
            entry["write"] = w;
        }

        // Replace the prior row(s) so the defaults table stays flat
        // (one row per table, no supersession games).
        for row in &existing {
            if row.data.get("table").and_then(|v| v.as_str()) == Some(table) {
                let _ = self.storage.delete(&row.id);
            }
        }
        self.storage
            .insert(&Record::new("_axil_consent_defaults", entry))?;
        Ok(())
    }

    /// Read the default consent scope for a table.
    pub fn consent_default(&self, table: &str) -> Result<(Option<Value>, Option<Value>)> {
        let existing = self
            .storage
            .list("_axil_consent_defaults", usize::MAX, 0)
            .unwrap_or_default();
        for row in existing {
            if row.data.get("table").and_then(|v| v.as_str()) == Some(table) {
                let read = row.data.get("read").cloned();
                let write = row.data.get("write").cloned();
                return Ok((read, write));
            }
        }
        Ok((None, None))
    }

    /// Apply this DB's per-table defaults to the given record in place.
    /// Callers typically invoke this right after building a new record.
    pub fn apply_consent_defaults(&self, record: &mut Record) -> Result<()> {
        let (read, write) = self.consent_default(&record.table)?;
        if read.is_some() || write.is_some() {
            record.set_consent(read, write);
        }
        Ok(())
    }

    /// Insert an entity bridge into the `_entity_bridges` table. If an
    /// existing row has the same (local, remote_ws, remote_member,
    /// remote_canonical) tuple, it is replaced — bridges are idempotent
    /// by identity, not by insertion.
    pub fn upsert_bridge(&self, bridge: &Value) -> Result<Record> {
        let key = bridge_key(bridge).ok_or_else(|| {
            AxilError::InvalidQuery("bridge must include local_canonical + remote_* fields".into())
        })?;
        let existing = self
            .storage
            .list("_entity_bridges", usize::MAX, 0)
            .unwrap_or_default();
        for row in existing {
            if bridge_key(&row.data).as_deref() == Some(key.as_str()) {
                let _ = self.storage.delete(&row.id);
            }
        }
        let record = Record::new("_entity_bridges", bridge.clone());
        self.storage.insert(&record)?;
        Ok(record)
    }

    /// List bridges, optionally filtered by local canonical id and/or remote member label.
    pub fn list_bridges(
        &self,
        local_canonical: Option<&str>,
        remote_member_id: Option<&str>,
    ) -> Result<Vec<Record>> {
        let rows = self
            .storage
            .list("_entity_bridges", usize::MAX, 0)
            .unwrap_or_default();
        Ok(rows
            .into_iter()
            .filter(|r| {
                if let Some(lc) = local_canonical {
                    if r.data.get("local_canonical").and_then(|v| v.as_str()) != Some(lc) {
                        return false;
                    }
                }
                if let Some(m) = remote_member_id {
                    if r.data.get("remote_member_id").and_then(|v| v.as_str()) != Some(m) {
                        return false;
                    }
                }
                true
            })
            .collect())
    }

    /// Mark bridges as `dangling` when their remote canonical id no
    /// longer appears locally (best-effort check: can only verify
    /// bridges whose "local" side references an entity this DB knows
    /// about). Returns (verified, dangling_marked).
    pub fn verify_bridges(&self) -> Result<(usize, usize)> {
        let bridges = self
            .storage
            .list("_entity_bridges", usize::MAX, 0)
            .unwrap_or_default();
        let entities = self
            .storage
            .list("_entities", usize::MAX, 0)
            .unwrap_or_default();
        let canonical_ids: std::collections::HashSet<String> = entities
            .iter()
            .filter_map(|r| {
                r.data
                    .get("canonical_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .collect();

        let mut verified = 0;
        let mut dangling = 0;
        for bridge in bridges {
            let local = bridge.data.get("local_canonical").and_then(|v| v.as_str());
            let already_dangling = bridge
                .data
                .get("dangling")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let still_present = local.map(|l| canonical_ids.contains(l)).unwrap_or(false);

            if still_present {
                verified += 1;
                if already_dangling {
                    let mut new_data = bridge.data.clone();
                    if let Value::Object(map) = &mut new_data {
                        map.insert("dangling".to_string(), Value::Bool(false));
                    }
                    self.storage.update(&bridge.id, new_data)?;
                }
            } else {
                dangling += 1;
                if !already_dangling {
                    let mut new_data = bridge.data.clone();
                    if let Value::Object(map) = &mut new_data {
                        map.insert("dangling".to_string(), Value::Bool(true));
                    }
                    self.storage.update(&bridge.id, new_data)?;
                }
            }
        }
        Ok((verified, dangling))
    }
}

fn bridge_key(bridge: &Value) -> Option<String> {
    let lc = bridge.get("local_canonical")?.as_str()?;
    let rws = bridge.get("remote_workspace_id")?.as_str()?;
    let rm = bridge.get("remote_member_id")?.as_str()?;
    let rc = bridge.get("remote_canonical")?.as_str()?;
    Some(format!("{lc}|{rws}|{rm}|{rc}"))
}

/// Recursively compute the total size of files in a directory.
fn dir_size(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .ok()
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| {
                    let meta = e.metadata().ok();
                    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                    if is_dir {
                        dir_size(&e.path())
                    } else {
                        meta.map(|m| m.len()).unwrap_or(0)
                    }
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Check if a record is marked as superseded.
///
/// Canonical marker is the top-level `data._superseded` flag (what
/// consolidation and the brain pipeline write). Two legacy spellings are
/// honored on read so records marked by older writers stay dead: the memory
/// extension's `data._meta.superseded` and the historical
/// `metadata.superseded`.
pub fn is_superseded_record(record: &Record) -> bool {
    // Check data field (where detect_conflicts persists it)
    if record.data.get("_superseded").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    // Legacy: the memory extension's `_meta` sub-object.
    if record
        .data
        .get("_meta")
        .and_then(|m| m.get("superseded"))
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        return true;
    }
    // Also check metadata for backward compatibility
    record
        .metadata
        .as_ref()
        .is_some_and(|meta| meta.get("superseded").and_then(|v| v.as_bool()) == Some(true))
}

/// Whether compaction may purge `record` for being superseded.
///
/// In user tables a superseded record is a stale revision, and compaction
/// purges it. In `_`-prefixed system/extension tables the supersede marker is
/// *history* owned by whatever wrote it: the memory extension's `history()` /
/// `supersede_chain()` exist to return superseded facts, and belief-revision
/// explanations follow `_superseded_by`. The insert path never auto-supersedes
/// inside those tables, so compaction leaves their superseded rows alone
/// (expiry still applies to them).
fn is_purgeable_superseded(record: &Record) -> bool {
    !record.table.starts_with('_') && is_superseded_record(record)
}

/// Check if a record is expired (has a valid_until in the past).
///
/// Canonical field is top-level `data.valid_until`; `metadata.valid_until`
/// and the memory extension's legacy `data._meta.valid_until` are honored
/// on read.
pub fn is_expired_record(record: &Record, now: &chrono::DateTime<chrono::Utc>) -> bool {
    // Check metadata.valid_until
    if let Some(ref meta) = record.metadata {
        if let Some(vu) = meta.get("valid_until").and_then(|v| v.as_str()) {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(vu) {
                if dt < *now {
                    return true;
                }
            }
        }
    }
    // Check data.valid_until
    if let Some(vu) = record.data.get("valid_until").and_then(|v| v.as_str()) {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(vu) {
            if dt < *now {
                return true;
            }
        }
    }
    // Legacy: the memory extension's `_meta.valid_until`.
    if let Some(vu) = record
        .data
        .get("_meta")
        .and_then(|m| m.get("valid_until"))
        .and_then(|v| v.as_str())
    {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(vu) {
            if dt < *now {
                return true;
            }
        }
    }
    false
}

/// Build a trend metric from start and end values.
fn make_trend(start: f64, end: f64) -> crate::diagnostics::MetricTrend {
    let change = if start > 0.0 {
        let pct = ((end - start) / start) * 100.0;
        if pct >= 0.0 {
            format!("+{:.0}%", pct)
        } else {
            format!("{:.0}%", pct)
        }
    } else if end > 0.0 {
        "+inf".to_string()
    } else {
        "0%".to_string()
    };
    crate::diagnostics::MetricTrend {
        start,
        end,
        change,
        alert: None,
    }
}

/// Report from auto-linking a record.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AutoLinkReport {
    /// Number of entities extracted from the record text.
    pub entities_found: usize,
    /// Number of graph edges created for entity mentions.
    pub edges_created: usize,
    /// Number of similarity-based links created.
    pub similarity_links: usize,
}

/// Report from warming up the database.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct WarmUpReport {
    /// Whether the warm-up completed.
    pub warmed_up: bool,
    /// Whether the vector index was rebuilt.
    pub vector_rebuilt: bool,
}

/// What [`Axil::prewarm`] loaded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct PrewarmReport {
    /// The embed that loads the model: `None` without an embedder, the
    /// error when it failed.
    pub embedder: Option<std::result::Result<(), String>>,
    /// The graph's state afterwards; `None` without a graph.
    pub graph: Option<crate::plugin::GraphState>,
}

/// Graph proximity of each candidate: its 1-hop neighbours among the seeds,
/// the [`GRAPH_SEEDS`] candidates closest to the query by vector, normalized
/// by its degree and the seed count, `links / sqrt(degree * seeds)`. Fixed
/// seeds make the score independent of the pool's size and of whatever
/// weakly matching records fill it; the degree keeps a hub linked to
/// everything from outscoring a record whose few links all land on seeds.
/// Only a candidate that is itself linked to an entity in `named` (the
/// entities the query names) gets one; with none named, nobody does.
fn compute_graph_proximity(
    gi: &dyn GraphIndex,
    candidates: &[(RecordId, f32)],
    named: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, f32> {
    let mut scores = std::collections::HashMap::new();
    if candidates.len() <= 1 || named.is_empty() {
        return scores;
    }
    let mut by_vector: Vec<&(RecordId, f32)> = candidates.iter().collect();
    by_vector.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    let seeds: std::collections::HashSet<String> = by_vector
        .iter()
        .take(GRAPH_SEEDS)
        .map(|(rid, _)| rid.as_str().to_string())
        .collect();

    for (rid, _) in candidates {
        // Distinct 1-hop neighbours: parallel edges count once.
        let neighbors: std::collections::HashSet<RecordId> = gi
            .neighbors(rid.clone(), None, Direction::Both)
            .unwrap_or_default()
            .into_iter()
            .collect();
        if !neighbors.iter().any(|nid| named.contains(nid.as_str())) {
            continue;
        }

        let connected = neighbors
            .iter()
            .filter(|nid| *nid != rid && seeds.contains(nid.as_str()))
            .count();

        if connected > 0 {
            let norm = ((neighbors.len() * seeds.len()) as f32).sqrt();
            let proximity = (connected as f32 / norm).min(1.0);
            scores.insert(rid.as_str().to_string(), proximity);
        }
    }

    scores
}

/// Extract text from a record for entity extraction.
fn record_text_for_entity(record: &Record) -> String {
    crate::util::record_text(record)
}

/// The dependency table `axil deps sync` writes (`docs` owns it).
const DEPS_TABLE: &str = "_deps";

/// The project a database belongs to: the parent of the `.axil/` directory
/// it sits in. A database anywhere else has no project, so its directory is
/// never scanned for manifests (it may be a home directory).
fn project_dir_of(db_path: &Path) -> Option<PathBuf> {
    let dir = db_path.parent()?;
    if dir.file_name()? != ".axil" {
        return None;
    }
    let project = dir.parent()?;
    Some(if project.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        project.to_path_buf()
    })
}

/// Collapse near-duplicate recall results in place.
///
/// Walks the score-sorted list keeping the first (highest-scored) member of
/// each near-duplicate cluster and dropping the rest, so the scarce `top_k`
/// slots aren't spent on near-identical restatements. Membership is decided by
/// lexical SimHash within `cfg.hamming_threshold` bits (greedy single-link
/// clustering), and is **scoped to the same `table`**: two records only
/// collapse if they live in the same table. This keeps a downstream
/// `--table`/table-scoped filter correct — recall runs before that filter, so
/// collapsing a wanted-table record into a higher-scored record in another
/// table (which the filter then drops) would silently lose it.
///
/// The collapse is intentionally *silent and lossless-in-spirit*: at the
/// conservative default threshold only near-exact duplicates (case/whitespace/
/// punctuation/tiny-edit variants of the same text) merge, so the kept
/// representative carries essentially the same content as the ones dropped.
/// Results whose normalized text is shorter than `cfg.min_text_len` are passed
/// through untouched (SimHash is unreliable on very short strings). The result
/// records are not mutated, so no recall-ephemeral state can leak into storage.
fn collapse_near_duplicates(
    results: &mut Vec<crate::scoring::RecallResult>,
    cfg: &crate::scoring::DedupConfig,
) {
    if results.len() < 2 {
        return;
    }
    // (fingerprint, index of the kept representative in `out`).
    let mut kept: Vec<(u64, usize)> = Vec::with_capacity(results.len());
    let mut out: Vec<crate::scoring::RecallResult> = Vec::with_capacity(results.len());
    for r in std::mem::take(results) {
        let norm = crate::simhash::normalize(&crate::util::record_text(&r.record));
        if norm.chars().count() < cfg.min_text_len {
            out.push(r);
            continue;
        }
        let fp = crate::simhash::simhash(&norm);
        let is_dup = kept.iter().any(|(kfp, idx)| {
            crate::simhash::hamming(*kfp, fp) <= cfg.hamming_threshold
                && out[*idx].record.table == r.record.table
        });
        if is_dup {
            // Near-exact, same-table duplicate of a higher-scored representative
            // already kept — drop it so it doesn't consume a top_k slot.
            continue;
        }
        kept.push((fp, out.len()));
        out.push(r);
    }
    *results = out;
}

/// Minimum kept-text length (chars) below which completeness widening is a
/// no-op. DEFLATE ratios on a handful of bytes are dominated by header
/// overhead and say nothing about content diversity.
const WIDEN_MIN_KEPT_CHARS: usize = 64;

/// DEFLATE (level 1) compression ratio of `text`: `compressed_len /
/// original_len`. A *lower* ratio means more internal redundancy (more
/// compressible). Returns `1.0` for empty input (nothing to compress).
///
/// Level 1 is the spec's "zlib L1" — cheapest pass, and the ratio *gap*
/// between two texts is what matters, not the absolute ratio, so a fast level
/// is sufficient.
fn deflate_ratio(text: &str) -> f64 {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return 1.0;
    }
    use std::io::Write;
    let mut encoder =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(1));
    if encoder.write_all(bytes).is_err() {
        return 1.0;
    }
    match encoder.finish() {
        Ok(compressed) => compressed.len() as f64 / bytes.len() as f64,
        Err(_) => 1.0,
    }
}

/// Decide whether the top-`top_k` cut over `pool_texts` dropped a diverse
/// cluster, and if so return the widened k to re-trim to.
///
/// `pool_texts` is the per-result text of the full (post-dedup) candidate pool,
/// already sorted best-first. Returns `Some(new_k)` only when widening should
/// happen, where `new_k > top_k`; `None` is a no-op.
///
/// Heuristic (spec 20.4): if the kept top-k subset compresses *materially
/// better* than the whole pool — `pool_ratio - kept_ratio > threshold` — then
/// the kept set is far more redundant than the larger pool, so a distinct
/// diverse cluster was likely cut. Widen k conservatively (toward the pool, by
/// a bounded amount) and re-trim once.
fn completeness_widen_target(pool_texts: &[String], top_k: usize, threshold: f32) -> Option<usize> {
    let candidate_count = pool_texts.len();
    // Nothing past the cut to recover, or a degenerate cut.
    if top_k == 0 || candidate_count <= top_k {
        return None;
    }

    let kept: String = pool_texts[..top_k].join("\n");
    // Too little kept text for a DEFLATE ratio to mean anything.
    if kept.chars().count() < WIDEN_MIN_KEPT_CHARS {
        return None;
    }
    let cand: String = pool_texts.join("\n");

    let kept_ratio = deflate_ratio(&kept);
    let pool_ratio = deflate_ratio(&cand);

    // Widen when the kept set is far more compressible (redundant) than the
    // pool it was cut from — a diverse cluster sits just past the cut.
    if (pool_ratio - kept_ratio) as f32 > threshold {
        // Conservative, bounded, single-shot: bump toward the pool by up to
        // 1.5x top_k, capped by what's actually available.
        let widened = ((top_k as f64) * 1.5).ceil() as usize;
        let new_k = widened.min(candidate_count).max(top_k + 1);
        Some(new_k)
    } else {
        None
    }
}

/// Widen the top-k cut over `results` (sorted best-first) when the kept subset
/// is suspiciously more compressible than the full candidate pool — a sign a
/// distinct diverse cluster would be dropped by a naive `truncate(top_k)`.
///
/// Mutates `top_k` in place (the caller then truncates to it). Bounded to a
/// single re-trim and one extra compression pass over the pool/kept text, so
/// it stays cheap on the hot recall path.
fn widen_k_for_completeness(
    results: &[crate::scoring::RecallResult],
    top_k: &mut usize,
    cfg: &crate::scoring::DedupConfig,
) {
    if results.len() <= *top_k {
        return;
    }
    let texts: Vec<String> = results
        .iter()
        .map(|r| crate::util::record_text(&r.record))
        .collect();
    if let Some(new_k) = completeness_widen_target(&texts, *top_k, cfg.widen_threshold) {
        *top_k = new_k;
    }
}

/// Split text into overlapping char windows. Respects UTF-8 boundaries.
/// Returns a single chunk when text is shorter than `max_chars`.
fn chunk_by_chars(text: &str, max_chars: usize, stride: usize) -> Vec<String> {
    if max_chars == 0 || text.is_empty() {
        return Vec::new();
    }
    if text.len() <= max_chars {
        return vec![text.to_string()];
    }
    // Guard against zero-stride infinite loops.
    let stride = stride.max(1).min(max_chars);
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < text.len() {
        let start = text.floor_char_boundary(pos);
        let end = text.floor_char_boundary(pos.saturating_add(max_chars).min(text.len()));
        if start >= end {
            break;
        }
        out.push(text[start..end].to_string());
        if end >= text.len() {
            break;
        }
        pos = pos.saturating_add(stride);
    }
    out
}

fn l2_norm(v: &[f32]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

fn cosine(q: &[f32], q_norm: f32, v: &[f32]) -> f32 {
    if q.len() != v.len() || q_norm == 0.0 {
        return 0.0;
    }
    let dot: f32 = q.iter().zip(v.iter()).map(|(a, b)| a * b).sum();
    let v_norm = l2_norm(v);
    if v_norm == 0.0 {
        return 0.0;
    }
    dot / (q_norm * v_norm)
}

fn parse_source_record_id(record: &Record) -> Option<RecordId> {
    record
        .data
        .get("source_record")
        .and_then(|v| v.as_str())
        .and_then(|s| RecordId::from_string(s).ok())
}

/// The line put before a piece of a record's text when the piece is
/// embedded on its own (a recall unit, or a chunk the query-time rerank
/// cuts): the record's table and date, and the files and entities it names.
/// A piece cut out of a long record no longer says what the record is
/// about or when it happened; the header says it again. The stored and
/// FTS-indexed text stays the piece alone.
fn recall_unit_header(record: &Record) -> String {
    let mut header = format!(
        "{}, {}",
        record.table,
        crate::temporal::record_time(record).format("%Y-%m-%d")
    );
    let names = |key: &str| -> Vec<&str> {
        match record.data.get(key) {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).take(5).collect(),
            _ => Vec::new(),
        }
    };
    for (key, label) in [("files", "files"), ("file", "files"), ("entities", "entities")] {
        let found = names(key);
        if !found.is_empty() {
            header.push_str(&format!("; {label}: {}", found.join(", ")));
        }
    }
    header
}

/// A recall unit's text as it is embedded: [`recall_unit_header`] first.
fn with_unit_header(header: &str, piece: &str) -> String {
    format!("{header}\n{piece}")
}

/// The pieces query-time chunking cuts a record's text into, alone and as
/// they are embedded: headed like the stored units, so both kinds of window
/// result are scored against the same kind of text. `None` for a record
/// without text.
fn cut_into_pieces(
    record: &Record,
    model: &str,
    qtc: &crate::scoring::QtcConfig,
) -> Option<(Vec<String>, UnembeddedPieces)> {
    let text = crate::util::searchable_text(&record.data);
    if text.trim().is_empty() {
        return None;
    }
    let pieces = chunk_by_chars(&text, qtc.chunk_chars, qtc.stride_chars);
    if pieces.is_empty() {
        return None;
    }
    let header = recall_unit_header(record);
    let texts: Vec<String> = pieces
        .iter()
        .map(|piece| with_unit_header(&header, piece))
        .collect();
    let fingerprint = crate::piece_vectors::fingerprint(model, &texts);
    let cut = UnembeddedPieces {
        id: record.id.clone(),
        texts,
        fingerprint,
    };
    Some((pieces, cut))
}

/// These pieces' vectors as [`Storage::put_piece_vectors`] takes them, without
/// the ones that can't be used again.
fn piece_vector_entries<'a>(
    embedded: impl IntoIterator<Item = (&'a UnembeddedPieces, &'a [Vec<f32>])>,
) -> Vec<(RecordId, Vec<u8>)> {
    embedded
        .into_iter()
        .filter(|(pieces, vectors)| pieces.texts.len() == vectors.len())
        .filter_map(|(pieces, vectors)| {
            let bytes = crate::piece_vectors::encode(&pieces.fingerprint, vectors)?;
            Some((pieces.id.clone(), bytes))
        })
        .collect()
}

fn recall_chunk_ids(record: &Record) -> Vec<RecordId> {
    record
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("_recall_chunk_ids"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .filter_map(|s| RecordId::from_string(s).ok())
        .collect()
}

#[derive(Clone)]
struct RecallCandidate {
    record: Record,
    vector_score: f32,
    fts_score: f32,
    first_rank: usize,
    /// Reciprocal Rank Fusion score combining vector + FTS rank positions.
    /// rrf_score = sum(1/(k + rank)) across each list the candidate appears in.
    rrf_score: f32,
    /// 0-based rank of this candidate in the FTS list, if it appeared there.
    /// Used to apply the identifier tilt — an extra RRF term computed with a
    /// shrunk constant so exact lexical matches dominate identifier lookups.
    fts_rank: Option<usize>,
}

impl Axil {
    /// Sync recall chunks for an entire batch of records in one pass.
    ///
    /// Flattens every chunk across every record, issues one micro-batched
    /// embed call chain, then fans vectors and chunk records back out. This
    /// replaces the per-record `sync_recall_chunks_for_record` loop in
    /// `insert_batch_records`, which paid the ONNX session-mutex cost once
    /// per record. For the LongMemEval bench (50 sessions × ~7 chunks each)
    /// the flat path cuts insert wall-clock roughly 5-8×.
    fn batch_sync_recall_chunks(&self, records: &[Record]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        if !self.has_vector_index() && !self.has_fts_index() {
            return Ok(());
        }

        let has_vector = self.has_vector_index() && self.has_embedder();
        let has_fts = self.has_fts_index();

        // For each source record, compute its chunks and assemble chunk
        // Records. Records whose text produces ≤1 chunk get a cleared
        // `_recall_chunk_ids` metadata write and are otherwise skipped.
        struct RecordPlan {
            source_idx: usize,
            chunk_records: Vec<Record>,
            chunk_texts: Vec<String>,
        }
        let mut plans: Vec<RecordPlan> = Vec::with_capacity(records.len());

        for (source_idx, record) in records.iter().enumerate() {
            if record.table.starts_with('_') {
                continue;
            }
            // Drop any prior chunks up front so reindexing stays consistent.
            self.delete_recall_chunks_for_source(record)?;

            let text = crate::util::searchable_text(&record.data);
            let chunks = crate::util::recall_units(&text);
            if chunks.len() <= 1 {
                self.persist_recall_chunk_ids(record, &[])?;
                continue;
            }

            let chunk_count = chunks.len();
            let chunk_records: Vec<Record> = chunks
                .iter()
                .enumerate()
                .map(|(chunk_idx, chunk)| {
                    let mut r = Record::new(
                        RECALL_CHUNKS_TABLE,
                        serde_json::json!({
                            "source_record": record.id.to_string(),
                            "source_table": record.table,
                            "chunk_idx": chunk_idx,
                            "chunk_count": chunk_count,
                            "content": chunk,
                        }),
                    );
                    r.created_at = record.created_at;
                    r.updated_at = record.created_at;
                    r
                })
                .collect();

            let header = recall_unit_header(record);
            plans.push(RecordPlan {
                source_idx,
                chunk_records,
                chunk_texts: chunks
                    .iter()
                    .map(|chunk| with_unit_header(&header, chunk))
                    .collect(),
            });
        }

        if plans.is_empty() {
            return Ok(());
        }

        // Single batch-insert for every chunk record across the whole input.
        let all_chunk_records: Vec<Record> = plans
            .iter()
            .flat_map(|p| p.chunk_records.iter().cloned())
            .collect();
        self.storage.insert_batch(&all_chunk_records)?;

        // Batch-embed all chunks from all records in one micro-batched loop.
        if has_vector {
            const MICRO_BATCH: usize = 32;
            let flat_texts: Vec<&str> = plans
                .iter()
                .flat_map(|p| p.chunk_texts.iter().map(String::as_str))
                .collect();
            let flat_ids: Vec<RecordId> = plans
                .iter()
                .flat_map(|p| p.chunk_records.iter().map(|r| r.id.clone()))
                .collect();
            debug_assert_eq!(flat_texts.len(), flat_ids.len());

            if let (Ok(embedder), Ok(vi)) = (self.require_embedder(), self.require_vector_index()) {
                let mut cursor = 0usize;
                while cursor < flat_texts.len() {
                    let end = (cursor + MICRO_BATCH).min(flat_texts.len());
                    let slice = &flat_texts[cursor..end];
                    let vectors = embedder.embed_batch(slice).or_else(|_| {
                        slice
                            .iter()
                            .map(|t| embedder.embed(t))
                            .collect::<Result<Vec<_>>>()
                    });
                    if let Ok(vecs) = vectors {
                        let batch: Vec<(RecordId, &[f32])> = vecs
                            .iter()
                            .enumerate()
                            .filter_map(|(i, vec)| {
                                flat_ids
                                    .get(cursor + i)
                                    .map(|id| (id.clone(), vec.as_slice()))
                            })
                            .collect();
                        let _ = vi.add_batch(&batch);
                    }
                    cursor = end;
                }
            }
        }

        // FTS-index every chunk's `content` through one commit (see
        // `SearchIndex::index_field_batch`).
        if has_fts {
            if let Ok(fi) = self.require_fts_index() {
                let entries: Vec<(&RecordId, &str)> = plans
                    .iter()
                    .flat_map(|p| p.chunk_records.iter())
                    .map(|cr| {
                        (
                            &cr.id,
                            cr.data
                                .get("content")
                                .and_then(|v| v.as_str())
                                .unwrap_or(""),
                        )
                    })
                    .collect();
                let _ = fi.index_field_batch("content", &entries);
            }
        }

        // Persist per-source-record `_recall_chunk_ids` metadata.
        for plan in &plans {
            let source = &records[plan.source_idx];
            let ids: Vec<RecordId> = plan.chunk_records.iter().map(|r| r.id.clone()).collect();
            self.persist_recall_chunk_ids(source, &ids)?;
        }

        Ok(())
    }

    fn sync_recall_chunks_for_record(&self, record: &Record) -> Result<()> {
        if record.table.starts_with('_') || (!self.has_vector_index() && !self.has_fts_index()) {
            return Ok(());
        }

        self.delete_recall_chunks_for_source(record)?;

        let text = crate::util::searchable_text(&record.data);
        let chunks = crate::util::recall_units(&text);
        if chunks.len() <= 1 {
            self.persist_recall_chunk_ids(record, &[])?;
            return Ok(());
        }

        let chunk_count = chunks.len();
        let has_vector = self.has_vector_index() && self.has_embedder();
        let has_fts = self.has_fts_index();

        // Build all chunk records and batch-insert into storage (single transaction).
        let chunk_records: Vec<Record> = chunks
            .iter()
            .enumerate()
            .map(|(chunk_idx, chunk)| {
                let mut r = Record::new(
                    RECALL_CHUNKS_TABLE,
                    serde_json::json!({
                        "source_record": record.id.to_string(),
                        "source_table": record.table,
                        "chunk_idx": chunk_idx,
                        "chunk_count": chunk_count,
                        "content": chunk,
                    }),
                );
                r.created_at = record.created_at;
                r.updated_at = record.created_at;
                r
            })
            .collect();
        self.storage.insert_batch(&chunk_records)?;

        // Batch embed all chunks in one ONNX call.
        if has_vector {
            let header = recall_unit_header(record);
            let embedded: Vec<String> = chunks
                .iter()
                .map(|chunk| with_unit_header(&header, chunk))
                .collect();
            let chunk_texts: Vec<&str> = embedded.iter().map(String::as_str).collect();
            if let (Ok(embedder), Ok(vi)) = (self.require_embedder(), self.require_vector_index()) {
                let vectors = embedder.embed_batch(&chunk_texts).or_else(|_| {
                    chunk_texts
                        .iter()
                        .map(|t| embedder.embed(t))
                        .collect::<Result<Vec<_>>>()
                });
                if let Ok(vecs) = vectors {
                    let batch: Vec<(RecordId, &[f32])> = vecs
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i < chunk_records.len())
                        .map(|(i, vec)| (chunk_records[i].id.clone(), vec.as_slice()))
                        .collect();
                    let _ = vi.add_batch(&batch);
                }
            }
        }

        // FTS-index all chunks through one commit (see `index_field_batch`).
        if has_fts {
            if let Ok(fi) = self.require_fts_index() {
                let entries: Vec<(&RecordId, &str)> = chunk_records
                    .iter()
                    .map(|cr| {
                        (
                            &cr.id,
                            cr.data
                                .get("content")
                                .and_then(|v| v.as_str())
                                .unwrap_or(""),
                        )
                    })
                    .collect();
                let _ = fi.index_field_batch("content", &entries);
            }
        }

        let chunk_ids: Vec<RecordId> = chunk_records.iter().map(|r| r.id.clone()).collect();
        self.persist_recall_chunk_ids(record, &chunk_ids)?;
        Ok(())
    }

    fn delete_recall_chunks_for_source(&self, source_record: &Record) -> Result<()> {
        for chunk_id in recall_chunk_ids(source_record) {
            let _ = self.delete(&chunk_id);
        }
        Ok(())
    }

    fn persist_recall_chunk_ids(
        &self,
        source_record: &Record,
        chunk_ids: &[RecordId],
    ) -> Result<()> {
        let mut record = source_record.clone();
        let meta = record.metadata.get_or_insert_with(|| serde_json::json!({}));
        if let Some(obj) = meta.as_object_mut() {
            if chunk_ids.is_empty() {
                obj.remove("_recall_chunk_ids");
                if obj.is_empty() {
                    record.metadata = None;
                }
            } else {
                let ids: Vec<String> = chunk_ids.iter().map(ToString::to_string).collect();
                obj.insert("_recall_chunk_ids".to_string(), serde_json::json!(ids));
            }
        }
        self.storage.insert(&record)?;
        Ok(())
    }

    /// Query-Time Chunk reranking: blends the best chunk-level cosine against
    /// the query into the fused score of a window of candidates, as
    /// `alpha * best_chunk + (1 - alpha) * fused`.
    ///
    /// The window is the `qtc.top_k` most relevant candidates: ranked by fused
    /// score without the recency term, equal ones by record id. Recency still
    /// counts in every final score, but it no longer decides who gets the
    /// blend. When the window followed the plain fused order, recency
    /// dominated it (a fresh commit gained about 0.14), so an old record that
    /// matched the query best could sit outside and never be rescored.
    /// Blending every candidate instead removed the window but also its gate:
    /// records with a high cosine and nothing else in their favour (file
    /// summaries, code proxies) then outranked the answers, and dogfood hit@5
    /// fell from 0.91 to 0.88.
    ///
    /// Records long enough to be chunked at insert are scored from their
    /// chunks' stored vectors; shorter ones have their `searchable_text`
    /// chunked here, and only the chunks no earlier call embedded are embedded
    /// now (see [`crate::piece_vectors`]). The record's own stored vector is
    /// no substitute: for code proxies and file summaries it embeds different
    /// text, and using it cost the dogfood eval's hit@1 about 3.5 points.
    ///
    /// The blend is all or nothing. Blended and unblended scores are on
    /// different scales, so when `cfg.deadline` comes before the window is
    /// done, no score changes.
    ///
    /// Caller is responsible for the subsequent re-sort.
    fn apply_query_time_chunks(
        &self,
        results: &mut [crate::scoring::RecallResult],
        query_vec: &[f32],
        embedder: &dyn crate::plugin::TextEmbedder,
        qtc: &crate::scoring::QtcConfig,
        cfg: &crate::scoring::RecallConfig,
    ) {
        if results.is_empty() || qtc.chunk_chars == 0 || qtc.top_k == 0 {
            return;
        }

        let q_norm = l2_norm(query_vec);
        if q_norm == 0.0 {
            return;
        }

        let alpha = qtc.alpha.clamp(0.0, 1.0);
        let relevance: Vec<f32> = results
            .iter()
            .map(|r| {
                r.explanation.relevance.unwrap_or_else(|| {
                    let recency = crate::scoring::recency_decay(
                        &r.record.created_at,
                        &cfg.now,
                        cfg.recency_half_life_hours,
                    );
                    r.score - cfg.weights.recency * recency
                })
            })
            .collect();
        let mut window: Vec<usize> = (0..results.len()).collect();
        window.sort_by(|a, b| {
            relevance[*b]
                .partial_cmp(&relevance[*a])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| results[*a].record.id.cmp(&results[*b].record.id))
        });
        window.truncate(qtc.top_k);

        // Best chunk cosine per window result, and the chunk's text where the
        // record has more than one. Applied together at the end.
        let mut rescored: Vec<(usize, f32, Option<String>)> = Vec::new();
        // Window results without stored chunk vectors: `pieces` keeps each
        // chunk's own text (`cut` holds it as embedded, headed) for the
        // snippet.
        struct Pending {
            result: usize,
            pieces: Vec<String>,
            cut: UnembeddedPieces,
        }
        let model = embedder.model_identity();
        let mut pending: Vec<Pending> = Vec::new();
        for i in window {
            let record = &results[i].record;
            if let Some((best, unit)) =
                self.qtc_best_cosine_from_stored_chunks(record, query_vec, q_norm)
            {
                rescored.push((i, best, self.recall_unit_text(&unit)));
                continue;
            }
            let model = model.as_deref().unwrap_or_default();
            if let Some((pieces, cut)) = cut_into_pieces(record, model, qtc) {
                pending.push(Pending {
                    result: i,
                    pieces,
                    cut,
                });
            }
        }

        let mut vectors: Vec<Option<Vec<Vec<f32>>>> = vec![None; pending.len()];
        if model.is_some() {
            let of = |cut: &UnembeddedPieces, bytes: &[u8]| {
                let (pieces, width) = (cut.texts.len(), query_vec.len());
                crate::piece_vectors::decode(bytes, &cut.fingerprint, pieces, width)
            };
            let ids: Vec<&RecordId> = pending.iter().map(|p| &p.cut.id).collect();
            let kept = self
                .storage
                .piece_vectors(&ids)
                .unwrap_or_else(|_| vec![None; ids.len()]);
            let new = self.new_piece_vectors.lock();
            for ((slot, p), kept) in vectors.iter_mut().zip(&pending).zip(kept) {
                *slot = kept
                    .and_then(|bytes| of(&p.cut, &bytes))
                    .or_else(|| of(&p.cut, new.get(&p.cut.id)?));
            }
        }
        let missing: Vec<usize> = (0..pending.len())
            .filter(|&at| vectors[at].is_none())
            .collect();
        let lists: Vec<&[String]> = missing
            .iter()
            .map(|&at| pending[at].cut.texts.as_slice())
            .collect();
        let (embedded, finished) = crate::piece_vectors::embed_lists(embedder, &lists, cfg.deadline);
        if model.is_some() {
            let new = missing
                .iter()
                .zip(&embedded)
                .filter_map(|(&at, vectors)| Some((&pending[at].cut, vectors.as_deref()?)));
            let entries = piece_vector_entries(new);
            if !entries.is_empty() {
                let mut waiting = self.new_piece_vectors.lock();
                // Bounded, for a caller that never keeps any.
                if waiting.len() >= 1_000 {
                    waiting.clear();
                }
                waiting.extend(entries);
            }
            if cfg.keep_vectors {
                // Only a saving for later recalls: a failed write leaves this
                // one's answer as it is.
                let _ = self.keep_new_piece_vectors();
            }
        }
        if !finished {
            crate::diagln!(
                "axil: recall had no time left to rescore its best hits; \
                 they are ranked without it"
            );
            return;
        }
        for (at, new) in missing.into_iter().zip(embedded) {
            vectors[at] = new;
        }

        for (p, vectors) in pending.into_iter().zip(vectors) {
            // Its pieces failed to embed: the result keeps its score.
            let Some(vectors) = vectors else { continue };
            let (best_at, best) = vectors
                .iter()
                .map(|vec| cosine(query_vec, q_norm, vec))
                .enumerate()
                .fold((0, 0.0f32), |kept, (at, sim)| {
                    if sim > kept.1 {
                        (at, sim)
                    } else {
                        kept
                    }
                });
            let snippet = (p.pieces.len() > 1)
                .then(|| p.pieces.get(best_at).cloned())
                .flatten();
            rescored.push((p.result, best, snippet));
        }

        for (i, best, snippet) in rescored {
            let result = &mut results[i];
            result.score = alpha * best + (1.0 - alpha) * result.score;
            result
                .explanation
                .signals
                .push(("qtc_best_chunk".to_string(), best));
            result.explanation.best_chunk = snippet;
        }
    }

    /// Keep these vectors for the pieces they were embedded from, so that no
    /// recall embeds them again. Each list has one vector per piece; a list
    /// that doesn't, or that holds a number that is not finite, is left out,
    /// and so is a record that was deleted in the meantime. Returns how many
    /// records' vectors were kept: none on a read-only handle, or while another
    /// thread writes.
    pub fn keep_piece_vectors<'a>(
        &self,
        embedded: impl IntoIterator<Item = (&'a UnembeddedPieces, &'a [Vec<f32>])>,
    ) -> Result<usize> {
        self.storage
            .put_piece_vectors(&piece_vector_entries(embedded))
    }

    /// Keep the vectors that recalls with
    /// [`keep_vectors`](crate::scoring::RecallConfig::keep_vectors) off have
    /// made on this handle. Writes nothing when there are none, on a read-only
    /// handle, and while another thread writes; the vectors are dropped then,
    /// and a later recall makes them again. Returns how many records' vectors
    /// were kept.
    pub fn keep_new_piece_vectors(&self) -> Result<usize> {
        let new = std::mem::take(&mut *self.new_piece_vectors.lock());
        let entries: Vec<(RecordId, Vec<u8>)> = new.into_iter().collect();
        self.storage.put_piece_vectors(&entries)
    }

    /// Which of the newest `limit` memory records recall would still have to
    /// embed at query time, newest first: the ones with no vectors kept for
    /// their pieces as [`QtcConfig::default`](crate::scoring::QtcConfig) cuts
    /// them. Embed them with [`embed_pieces`](crate::piece_vectors::embed_pieces)
    /// and hand the vectors to [`Axil::keep_piece_vectors`]. The two are apart
    /// so that a caller can close the database while the model runs.
    ///
    /// Empty without an embedder, or with one that has no
    /// [`model_identity`](crate::plugin::TextEmbedder::model_identity).
    pub fn unembedded_pieces(&self, limit: usize) -> Result<Vec<UnembeddedPieces>> {
        let Some(model) = self.embedder.as_ref().and_then(|e| e.model_identity()) else {
            return Ok(Vec::new());
        };
        let mut records: Vec<Record> = Vec::new();
        for table in self.storage.tables()? {
            if !table.starts_with('_') {
                records.extend(self.storage.list_newest(&table, limit)?);
            }
        }
        records.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        records.truncate(limit);

        let qtc = crate::scoring::QtcConfig::default();
        let cuts: Vec<UnembeddedPieces> = records
            .iter()
            .filter(|record| Self::is_embeddable(record) && !self.has_stored_chunk_vector(record))
            .filter_map(|record| cut_into_pieces(record, &model, &qtc).map(|(_, cut)| cut))
            .collect();
        let ids: Vec<&RecordId> = cuts.iter().map(|cut| &cut.id).collect();
        let kept = self.storage.piece_vectors(&ids)?;
        Ok(cuts
            .into_iter()
            .zip(kept)
            .filter(|(cut, kept)| {
                !kept
                    .as_ref()
                    .is_some_and(|bytes| crate::piece_vectors::is_current(bytes, &cut.fingerprint))
            })
            .map(|(cut, _)| cut)
            .collect())
    }

    /// Whether recall scores the record from chunk vectors stored at insert.
    fn has_stored_chunk_vector(&self, record: &Record) -> bool {
        self.vector_index.as_ref().is_some_and(|vi| {
            recall_chunk_ids(record)
                .iter()
                .any(|chunk| matches!(vi.get_vector(chunk), Ok(Some(_))))
        })
    }

    /// The stored text of a recall unit.
    fn recall_unit_text(&self, unit: &RecordId) -> Option<String> {
        let unit = self.storage.get(unit).ok()??;
        unit.data.get("content")?.as_str().map(str::to_string)
    }

    /// If the source record has index-time chunks registered, pull each
    /// chunk's stored vector from the vector index and return the max
    /// cosine against the query, with the chunk that scored it. Returns
    /// `None` when:
    /// - the record has no registered chunks (short content → no chunking)
    /// - the vector index is missing or doesn't implement `get_vector`
    /// - every chunk vector lookup fails
    ///
    /// The `None` signal tells the caller to fall back to query-time
    /// embedding.
    fn qtc_best_cosine_from_stored_chunks(
        &self,
        source_record: &Record,
        query_vec: &[f32],
        query_norm: f32,
    ) -> Option<(f32, RecordId)> {
        let chunk_ids = recall_chunk_ids(source_record);
        if chunk_ids.is_empty() {
            return None;
        }
        let vi = self.vector_index.as_ref()?;

        let mut best: Option<(f32, RecordId)> = None;
        for chunk_id in chunk_ids {
            let Ok(Some(chunk_vec)) = vi.get_vector(&chunk_id) else {
                continue;
            };
            let sim = cosine(query_vec, query_norm, &chunk_vec);
            if sim.is_finite() && best.as_ref().is_none_or(|(kept, _)| sim > *kept) {
                best = Some((sim, chunk_id));
            }
        }
        best
    }

    fn resolve_recall_candidate(
        &self,
        candidate_id: &RecordId,
    ) -> Result<Option<(RecordId, Record)>> {
        let Some(record) = self.storage.get(candidate_id)? else {
            return Ok(None);
        };
        if record.table != RECALL_CHUNKS_TABLE {
            return Ok(Some((record.id.clone(), record)));
        }

        let Some(source_id) = parse_source_record_id(&record) else {
            return Ok(None);
        };
        let Some(source_record) = self.storage.get(&source_id)? else {
            return Ok(None);
        };
        Ok(Some((source_id, source_record)))
    }

    /// Ids of the `_entities` rows the query names, found through the entity
    /// key index. Empty when the query names none, or when the index cannot
    /// answer (not built, or left stale by another writer): recall then has
    /// no evidence for graph proximity and leaves it out.
    fn query_entity_ids(&self, query: &str) -> std::collections::HashSet<String> {
        let entities = crate::entity::extract_entities(query);
        if entities.is_empty() {
            return std::collections::HashSet::new();
        }
        let keys: Vec<String> = entities
            .iter()
            .map(|e| entity_canonical_id(e, None))
            .collect();
        let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        match self.storage.lookup_entity_keys(&key_refs) {
            Ok(crate::storage::EntityKeyLookup::Found(found)) => {
                found.into_values().map(|id| id.to_string()).collect()
            }
            _ => std::collections::HashSet::new(),
        }
    }

    /// Recall's vector candidates: the `want` nearest hits in the default
    /// vector index that are not code-index rows, each resolved as
    /// [`Axil::resolve_recall_candidate`] does, in rank order. A hit whose
    /// record is gone resolves to `None` and keeps its rank, as before.
    ///
    /// Code-search embeds code proxies and file / module / project summaries
    /// into the same index, and memory recall must not rank them: on the
    /// dogfood eval (snap-prefix, 2026-10-14), restoring the code-index
    /// vectors a dead `.vec` had left out took memory recall's hit@1 from 0.68
    /// to 0.58 while recall still ranked them
    /// (`benchmarks/results/dogfood-recall-2026-10-14-recall-skips-code-vectors-before.json`
    /// against `…-before-embedded.json`). Skipping them after
    /// the search would shrink the pool instead, so the search widens until
    /// `want` hits remain or the index runs out.
    fn recall_vector_hits(
        &self,
        vi: &dyn VectorIndex,
        query: &[f32],
        want: usize,
    ) -> Result<Vec<(Option<(RecordId, Record)>, f32)>> {
        let mut fetch = want;
        loop {
            let hits = vi.search(query, fetch)?;
            let exhausted = hits.len() < fetch;
            let mut kept = Vec::with_capacity(want);
            for (id, score) in hits {
                let resolved = self.resolve_recall_candidate(&id)?;
                if let Some((_, ref record)) = resolved {
                    if record.table.starts_with(CODE_INDEX_TABLE_PREFIX) {
                        continue;
                    }
                }
                kept.push((resolved, score));
                if kept.len() == want {
                    return Ok(kept);
                }
            }
            if exhausted || fetch == usize::MAX {
                return Ok(kept);
            }
            fetch = fetch.saturating_mul(4);
        }
    }
}

/// Pull the first file-path value out of a record's data, if any.
/// Walks well-known path fields in priority order. Used by `auto_link`
/// to scope provisional code-symbol ids per file.
pub(crate) fn pick_file_hint(data: &Value) -> Option<String> {
    let obj = data.as_object()?;
    for key in ["file", "path", "file_path"] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    for key in ["files", "files_changed", "files_modified"] {
        if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
            if let Some(s) = arr.iter().find_map(|v| v.as_str()) {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

/// Compute the canonical id for an entity.
///
/// Contract:
/// - Code symbols → `provisional:<hash>` keyed by (name, lang_hint, file_hint)
///   so the same display name in different languages or files does not
///   silently merge. SCIP ingest later rewrites these to grounded SCIP
///   symbol strings.
/// - Natural-language entities → normalized name.
pub(crate) fn entity_canonical_id(
    entity: &crate::entity::Entity,
    file_hint: Option<&str>,
) -> String {
    use crate::entity::EntityType;
    match &entity.entity_type {
        EntityType::CodeSymbol { lang_hint } => {
            crate::entity::provisional_canonical_id(&entity.name, lang_hint.as_deref(), file_hint)
        }
        _ => crate::entity::natural_canonical_id(&entity.name),
    }
}

#[cfg(test)]
mod database_file_name_tests {
    use super::is_database_file_name;

    #[test]
    fn the_database_and_everything_derived_from_its_path() {
        for name in [
            "memory.axil",
            "memory.axil.vec",
            "memory.axil.graph",
            "memory.axil.ts",
            "memory.axil.fts",
            "memory.axil.fts.old",
            "memory.axil.vec.code",
            "memory.axil.mmap",
            "memory.axil.branch-lock",
            "memory.axil.snapshots",
            "memory.axil.prefetch-cache",
            "memory.axil.vec-rebuild",
            "memory.axil.reembed-lock",
            "memory.axil.reembed-bak",
            "memory.axil.branch.try-1",
            "memory.axil.branch.try-1.ts",
            "memory.axil.branch.try-1.vec.code",
            "memory.axil.branch.try-1.staging-4242-1f3a0",
            "memory.axil.branch.try-1.staging-4242-1f3a0.fts",
        ] {
            assert!(is_database_file_name("memory.axil", name), "{name}");
        }
    }

    #[test]
    fn not_a_source_file_that_shares_the_name() {
        for name in [
            "memory.axil.helpers.ts",
            "memory.axil.vec.helpers.ts",
            "memory.axil.branch.try-1.helpers.ts",
            "memory.axil.branch.try-1.staging-4242.helpers.ts",
            "memory.axil.branch.has.dot",
            "memory.axilx.ts",
            "memory.ax",
            "other.axil.ts",
        ] {
            assert!(!is_database_file_name("memory.axil", name), "{name}");
        }
    }
}

#[cfg(test)]
mod project_dir_tests {
    use super::project_dir_of;
    use std::path::{Path, PathBuf};

    #[test]
    fn only_a_database_in_a_dot_axil_directory_has_a_project() {
        assert_eq!(
            project_dir_of(Path::new("/work/app/.axil/memory.axil")),
            Some(PathBuf::from("/work/app"))
        );
        assert_eq!(
            project_dir_of(Path::new(".axil/memory.axil")),
            Some(PathBuf::from("."))
        );
        for path in [
            "/home/me/memory.axil",
            "memory.axil",
            "/work/app/axil/memory.axil",
        ] {
            assert_eq!(project_dir_of(Path::new(path)), None, "{path}");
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
    fn only_rows_in_an_index_are_found() {
        let (db, _dir) = temp_db();
        let any = |table: &str| db.finds_any(table, |_| true).unwrap();
        db.insert("notes", json!({"n": 5})).unwrap();
        db.insert("_health_reports", json!({"summary": "Healthy."}))
            .unwrap();
        // The word is in it, but not as the name of a field.
        db.insert("_entities", json!({"entity": "fact", "name": "\"fact\":"}))
            .unwrap();
        db.insert("_entities", json!({"entity": "ledger", "fact": ""}))
            .unwrap();
        assert!(any("notes") && !any("_health_reports") && !any("_entities"));
        assert!(!any("_checkpoint_records"));
        let fact = json!({"entity": "ledger", "fact": "rounds to cents"});
        let fact = db.insert("_entities", fact).unwrap();
        assert!(any("_entities"));
        let other = |record: &Record| record.id != fact.id;
        assert!(!db.finds_any("_entities", other).unwrap());
    }

    #[cfg(feature = "encryption")]
    #[test]
    fn sealed_rows_are_found_too() {
        let dir = tempfile::tempdir().unwrap();
        let cipher = crate::crypto::Cipher::from_key_bytes(&[7; 32]).unwrap();
        let db = Axil::open(dir.path().join("test.axil")).with_cipher(cipher);
        let db = db.build().unwrap();
        let fact = json!({"entity": "ledger", "fact": "rounds to cents"});
        db.insert("_entities", fact).unwrap();
        assert!(db.finds_any("_entities", |_| true).unwrap());
    }

    /// The text each embedding writer embeds, spelled out, so a change to a
    /// table's entry in `EMBEDDED_TABLES` that its writer would not make
    /// fails here.
    #[test]
    fn rows_are_embedded_from_the_text_their_writers_embed() {
        let text = |table: &str, data: Value| Axil::embedding_text(&Record::new(table, data));
        assert_eq!(
            text(
                "_cache_entries",
                json!({"question": "how do I rebuild", "answer": "reembed", "hit_count": 0})
            )
            .as_deref(),
            Some("how do I rebuild")
        );
        assert_eq!(
            text("_preferences", json!({"key": "editor", "value": "vim"})).as_deref(),
            Some("editor: vim")
        );
        assert_eq!(
            text(
                "_procedures",
                json!({"pattern_name": "release", "description": "tag and publish"})
            )
            .as_deref(),
            Some("release: tag and publish")
        );
        assert_eq!(
            text("_entities", json!({"entity": "redb", "fact": "embedded"})).as_deref(),
            Some("redb: embedded")
        );
        // The rows entity extraction writes carry no fact, and get no vector.
        assert_eq!(text("_entities", json!({"canonical_id": "k"})), None);
        assert_eq!(
            text("_sessions", json!({"summary": "fixed the timeout"})).as_deref(),
            Some("fixed the timeout")
        );
        assert_eq!(text("_working", json!({"summary": "scratch"})), None);
        // Memory records are embedded from their searchable text.
        assert_eq!(
            text("decisions", json!({"summary": "use redb everywhere"})).as_deref(),
            Some("use redb everywhere")
        );
        // Reconciliation covers only the tables it covered before.
        let reconciled = |table: &str, data: Value| {
            Axil::embedded_internal_text(&Record::new(table, data)).is_some()
        };
        assert!(reconciled("_dep_docs", json!({"content": "docs"})));
        assert!(!reconciled(
            "_preferences",
            json!({"key": "k", "value": "v"})
        ));
    }

    /// Entity resolution must see what an older binary (one that does not
    /// maintain the `_entities` key index) wrote: resolving against a stale
    /// index would duplicate an entity it added, or link to one it deleted.
    #[test]
    fn entity_resolution_sees_an_older_writers_entities() {
        use crate::storage::EntityKeyIndexStatus;
        let (db, _dir) = temp_db();
        let entities = crate::entity::extract_entities("The `kafka_broker` carries AuditEvents");
        let key = entity_canonical_id(&entities[0], None);
        assert_eq!(
            db.storage.entity_key_index_status().unwrap(),
            EntityKeyIndexStatus::Absent,
            "opening does not build the index"
        );
        assert!(db.known_entities_for(&entities, None).unwrap().is_empty());
        assert!(
            db.storage.entity_key_index_ready().unwrap(),
            "the first resolution builds it"
        );

        let added = Record::new("_entities", json!({ "canonical_id": key }));
        db.storage.older_writer_insert(&added);
        let known = db.known_entities_for(&entities, None).unwrap();
        assert_eq!(known.get(&key), Some(&added.id), "no duplicate");
        assert!(db.storage.entity_key_index_ready().unwrap(), "rebuilt");

        db.storage.older_writer_delete(&added.id);
        let known = db.known_entities_for(&entities, None).unwrap();
        assert_eq!(known.get(&key), None, "no link to a deleted entity");

        let kept = db
            .storage
            .insert(&Record::new("_entities", json!({ "canonical_id": key })))
            .unwrap();
        db.storage
            .older_writer_update(&kept, json!({ "canonical_id": "renamed" }));
        let known = db.known_entities_for(&entities, None).unwrap();
        assert_eq!(known.get(&key), None, "the row no longer carries the key");
    }

    /// An in-place key rewrite by an older binary leaves the `_entities` list
    /// alone, so only a full check sees it; diagnostics report it and a heal
    /// rebuilds the index.
    #[test]
    fn heal_rebuilds_an_entity_key_index_an_older_writer_left_behind() {
        let (db, _dir) = temp_db();
        let id = db
            .storage
            .insert(&Record::new("_entities", json!({"canonical_id": "kafka"})))
            .unwrap();
        db.storage.ensure_entity_key_index().unwrap();
        assert!(!db
            .detect_problems()
            .iter()
            .any(|p| p.detector == "entity_key_index_drift"));

        db.storage
            .older_writer_update(&id, json!({"canonical_id": "rabbitmq"}));
        let problem = db
            .detect_problems()
            .into_iter()
            .find(|p| p.detector == "entity_key_index_drift")
            .expect("drift is reported");
        assert!(problem.auto_fixable);
        let recommended = db.report().unwrap().recommendations;
        assert!(
            recommended
                .iter()
                .any(|r| r.action == problem.recommendation && r.command == "axil heal --reindex"),
            "health-report points at the repair: {recommended:?}"
        );

        let report = db
            .heal_all(&crate::config::HealingConfig::default(), false)
            .unwrap();
        assert!(report
            .actions
            .iter()
            .any(|a| a.action == "entity_key_index_rebuild"));
        assert!(!db
            .detect_problems()
            .iter()
            .any(|p| p.detector == "entity_key_index_drift"));
        let found = db
            .storage
            .lookup_entity_keys(&["rabbitmq"])
            .unwrap()
            .into_found()
            .unwrap();
        assert_eq!(found["rabbitmq"], id);
    }

    /// Doctor reports where the `_entities` key index stands from its marker
    /// alone, and `detect` names the row a failed build stopped on, since
    /// nothing else would tell the user why auto-linking went back to
    /// scanning.
    #[test]
    fn doctor_and_detect_report_the_entity_key_index() {
        let (db, _dir) = temp_db();
        let check = |db: &Axil| {
            db.doctor()
                .unwrap()
                .checks
                .into_iter()
                .find(|c| c.name == "entity_key_index")
                .expect("an entity_key_index check")
        };
        assert_eq!(check(&db).status, Severity::Ok, "absent is not a problem");

        let good = db
            .storage
            .insert(&Record::new("_entities", json!({"canonical_id": "kafka"})))
            .unwrap();
        db.storage.ensure_entity_key_index().unwrap();
        assert_eq!(check(&db).status, Severity::Ok);

        let bad = Record::new("_entities", json!({"canonical_id": "broken"}));
        db.storage.older_writer_insert(&bad);
        let stale = check(&db);
        assert_eq!(stale.status, Severity::Warning);
        assert_eq!(stale.fix.as_deref(), Some("axil heal --reindex"));

        db.storage.older_writer_put_raw(&bad.id, b"not a record");
        assert!(db.repair_entity_key_index().is_err());
        let failed = check(&db);
        assert_eq!(failed.status, Severity::Warning);
        assert!(failed.detail.contains(bad.id.as_str()), "{}", failed.detail);
        let problem = db
            .detect_problems()
            .into_iter()
            .find(|p| p.detector == "entity_key_index_build_failed")
            .expect("the failed build is reported");
        assert!(problem.message.contains(bad.id.as_str()));
        assert!(!problem.auto_fixable, "nothing here can repair the row");
        assert!(!db
            .detect_problems()
            .iter()
            .any(|p| p.detector == "entity_key_index_drift"));

        // Once the bad row is gone the build is retried and succeeds.
        db.storage.older_writer_delete_raw(&bad.id);
        assert!(db.storage.ensure_entity_key_index().unwrap());
        assert_eq!(check(&db).status, Severity::Ok);
        let found = db
            .storage
            .lookup_entity_keys(&["kafka"])
            .unwrap()
            .into_found()
            .unwrap();
        assert_eq!(found["kafka"], good);
    }

    #[test]
    fn slow_query_threshold_loads_from_axil_toml() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("axil.toml"),
            "[debug]\nslow_query_threshold_ms = 5000\n",
        )
        .unwrap();
        let db = Axil::open(dir.path().join("test.axil")).build().unwrap();
        // 1s is slow under the 100ms default, not under the configured 5s.
        db.record_slow_query("query", 1_000.0, 1);
        assert!(db.slow_queries(None, None).is_empty());
        db.record_slow_query("query", 6_000.0, 1);
        assert_eq!(db.slow_queries(None, None).len(), 1);

        // Control: the default threshold logs the 1s query.
        let (plain, _plain_dir) = temp_db();
        plain.record_slow_query("query", 1_000.0, 1);
        assert_eq!(plain.slow_queries(None, None).len(), 1);
    }

    #[test]
    fn superseded_predicate_reads_all_schema_spellings() {
        // Canonical: top-level data field (what consolidation writes).
        let canonical = Record::new("decisions", json!({"_superseded": true, "summary": "old"}));
        assert!(is_superseded_record(&canonical));

        // Legacy: the memory extension's `_meta` sub-object.
        let extension = Record::new(
            "decisions",
            json!({"_meta": {"superseded": true}, "summary": "old"}),
        );
        assert!(is_superseded_record(&extension));

        // Legacy: historical metadata field.
        let mut legacy = Record::new("decisions", json!({"summary": "old"}));
        legacy.metadata = Some(json!({"superseded": true}));
        assert!(is_superseded_record(&legacy));

        let live = Record::new("decisions", json!({"summary": "current"}));
        assert!(!is_superseded_record(&live));
    }

    #[test]
    fn expired_predicate_reads_all_schema_spellings() {
        let now = chrono::Utc::now();
        let past = (now - chrono::Duration::hours(1)).to_rfc3339();

        let mut meta_stamped = Record::new("notes", json!({}));
        meta_stamped.data["_meta"]["valid_until"] = json!(past);
        assert!(is_expired_record(&meta_stamped, &now));

        let top = Record::new("notes", json!({"valid_until": past}));
        assert!(is_expired_record(&top, &now));

        let fresh = Record::new("notes", json!({}));
        assert!(!is_expired_record(&fresh, &now));
    }

    #[test]
    fn dead_records_are_counted_in_all_schema_spellings_without_reading_the_rest() {
        let (db, _dir) = temp_db();
        let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let bodies = [
            (json!({ "summary": "current" }), None),
            // Only talks about it.
            (json!({ "summary": "sets valid_until, superseded" }), None),
            (json!({ "valid_until": past }), None),
            (json!({ "_meta": { "valid_until": past } }), None),
            (json!({}), Some(json!({ "valid_until": past }))),
            (json!({ "_superseded": true }), None),
            (json!({ "_meta": { "superseded": true } }), None),
            (json!({}), Some(json!({ "superseded": true }))),
        ];
        for (data, metadata) in bodies {
            let mut record = Record::new("notes", data);
            record.metadata = metadata;
            db.storage.insert(&record).unwrap();
        }
        assert_eq!(db.count_dead_records(), (3, 3));
        let decoded = db.storage.scan_records_with_key(&["valid_until", "superseded"]);
        assert_eq!(decoded.unwrap().len(), 7);
    }

    /// Minimal vector index stub for doctor-problem tests.
    struct StubVectorIndex {
        skips: usize,
    }

    impl crate::plugin::VectorIndex for StubVectorIndex {
        fn add(&self, _id: RecordId, _vector: &[f32]) -> Result<()> {
            Ok(())
        }
        fn search(&self, _query: &[f32], _top_k: usize) -> Result<Vec<(RecordId, f32)>> {
            Ok(Vec::new())
        }
        fn count(&self) -> usize {
            0
        }
        fn dimensions(&self) -> usize {
            4
        }
        fn skipped_at_load(&self) -> usize {
            self.skips
        }
    }

    impl crate::plugin::Engine for StubVectorIndex {
        fn name(&self) -> &str {
            "stub-vector"
        }
        fn capabilities(&self) -> Vec<crate::plugin::Capability> {
            vec![crate::plugin::Capability::VectorSearch]
        }
        fn on_record_insert(&self, _record: &Record) -> Result<()> {
            Ok(())
        }
        fn on_record_delete(&self, _id: &RecordId) -> Result<()> {
            Ok(())
        }
    }

    /// A vector index whose first search is slow, like an HNSW index that
    /// builds its graph on first use. Counts every search.
    struct LazyBuildIndex {
        build: std::time::Duration,
        searches: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::plugin::VectorIndex for LazyBuildIndex {
        fn add(&self, _id: RecordId, _vector: &[f32]) -> Result<()> {
            Ok(())
        }
        fn search(&self, _query: &[f32], _top_k: usize) -> Result<Vec<(RecordId, f32)>> {
            use std::sync::atomic::Ordering;
            if self.searches.fetch_add(1, Ordering::SeqCst) == 0 {
                std::thread::sleep(self.build);
            }
            Ok(Vec::new())
        }
        fn count(&self) -> usize {
            0
        }
        fn dimensions(&self) -> usize {
            4
        }
    }

    impl crate::plugin::Engine for LazyBuildIndex {
        fn name(&self) -> &str {
            "lazy-build-vector"
        }
        fn capabilities(&self) -> Vec<crate::plugin::Capability> {
            vec![crate::plugin::Capability::VectorSearch]
        }
        fn on_record_insert(&self, _record: &Record) -> Result<()> {
            Ok(())
        }
        fn on_record_delete(&self, _id: &RecordId) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn bench_reports_the_first_vector_search_apart_from_the_timed_ones() {
        let build = std::time::Duration::from_millis(300);
        let searches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("bench-warmup.axil"))
            .with_vector_index(Box::new(LazyBuildIndex {
                build,
                searches: searches.clone(),
            }))
            .build()
            .unwrap();

        let report = db.bench().unwrap();
        let find = |prefix: &str| {
            report
                .benchmarks
                .iter()
                .find(|b| b.name.starts_with(prefix))
                .unwrap_or_else(|| panic!("no {prefix} result in {:?}", report.benchmarks))
        };
        let warmup = find("vector_index_warmup");
        let timed = find("vector_search_");

        assert_eq!(warmup.iterations, 1);
        assert!(warmup.avg_ms >= build.as_secs_f64() * 1000.0, "{warmup:?}");
        assert_eq!(
            searches.load(std::sync::atomic::Ordering::SeqCst),
            1 + timed.iterations,
            "one warm-up search, then the timed ones"
        );
        // Averaged in, the build alone would put every timed search at
        // build / iterations or more.
        let build_share_ms = build.as_secs_f64() * 1000.0 / timed.iterations as f64;
        assert!(timed.avg_ms < build_share_ms, "{timed:?}");
    }

    #[test]
    fn doctor_reports_unloadable_vectors_as_healable_problem() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doctor-skips.axil");
        let db = Axil::open(&path)
            .with_vector_index(Box::new(StubVectorIndex { skips: 2 }))
            .build()
            .unwrap();

        let problems = db.detect_problems();
        let hit = problems
            .iter()
            .find(|p| p.detector == "vector_load_skips")
            .expect("expected a vector_load_skips problem");
        assert!(hit.message.contains('2'));
        assert!(hit.recommendation.contains("heal --reindex"));
    }

    #[test]
    fn doctor_is_quiet_when_no_vectors_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doctor-clean.axil");
        let db = Axil::open(&path)
            .with_vector_index(Box::new(StubVectorIndex { skips: 0 }))
            .build()
            .unwrap();

        assert!(
            db.detect_problems()
                .iter()
                .all(|p| p.detector != "vector_load_skips")
        );
    }

    #[test]
    fn deleting_one_entity_doubts_only_its_beliefs() {
        let (db, _dir) = temp_db();

        let ent1 = db
            .insert("_entities", json!({"entity": "svc-a", "fact": "port 8080"}))
            .unwrap();
        let _ent2 = db
            .insert("_entities", json!({"entity": "svc-b", "fact": "port 9090"}))
            .unwrap();

        let b1 = db
            .insert(
                "_beliefs",
                json!({
                    "statement": "svc-a: runs on port 8080",
                    "confidence": 0.9,
                    "source": "consolidated",
                    "doubted": false,
                    "entity": "svc-a",
                }),
            )
            .unwrap();
        let b2 = db
            .insert(
                "_beliefs",
                json!({
                    "statement": "svc-b: runs on port 9090",
                    "confidence": 0.9,
                    "source": "consolidated",
                    "doubted": false,
                    "entity": "svc-b",
                }),
            )
            .unwrap();

        db.delete(&ent1.id).unwrap();

        let b1_after = db.get(&b1.id).unwrap().unwrap();
        assert_eq!(b1_after.data["doubted"], json!(true));

        let b2_after = db.get(&b2.id).unwrap().unwrap();
        assert_ne!(b2_after.data["doubted"], json!(true));
        assert_eq!(b2_after.data["confidence"], json!(0.9));
    }

    // Build a RecallResult with the given summary text + score.
    fn rr(summary: &str, score: f32) -> crate::scoring::RecallResult {
        crate::scoring::RecallResult {
            record: Record::new("decisions", json!({ "summary": summary })),
            score,
            explanation: crate::scoring::ScoreExplanation {
                signals: vec![],
                summary: String::new(),
                query_class: None,
                best_chunk: None,
                relevance: None,
            },
        }
    }

    #[test]
    fn collapse_near_duplicates_keeps_top_scored_representative() {
        let cfg = crate::scoring::DedupConfig {
            enabled: true,
            ..Default::default()
        };
        // 3 near-identical (case/whitespace/punctuation only) + 1 distinct,
        // already sorted by score descending as the recall path delivers them.
        let mut results = vec![
            rr("Use RRF fusion for recall because it is rank-based and robust", 0.9),
            rr("use rrf fusion for recall because it is rank-based and robust", 0.7),
            rr("Use RRF  fusion for recall because it is RANK-based and robust.", 0.6),
            rr("Switched the storage backend to redb for ACID single-file durability", 0.5),
        ];
        collapse_near_duplicates(&mut results, &cfg);

        // The two near-dups collapse into the highest-scored representative.
        assert_eq!(results.len(), 2, "expected near-dups collapsed to 2");
        // The surviving representative is the highest-scored cluster member...
        assert_eq!(results[0].score, 0.9);
        // ...and the distinct record survives. The records are not mutated —
        // no recall-ephemeral annotation is written into record.data (so nothing
        // can leak to storage via a later activation bump).
        assert_eq!(results[1].score, 0.5);
        assert!(results[0].record.data.get("_near_duplicates").is_none());
        assert!(results[1].record.data.get("_near_duplicates").is_none());
    }

    #[test]
    fn collapse_near_duplicates_does_not_cross_tables() {
        // Two byte-identical texts in DIFFERENT tables must NOT collapse: recall
        // runs before any `--table` filter, so a cross-table collapse could let
        // the filter silently drop a record the user explicitly asked for.
        let cfg = crate::scoring::DedupConfig {
            enabled: true,
            ..Default::default()
        };
        let text = "Use RRF fusion for recall because it is rank-based and robust";
        let mut a = rr(text, 0.9); // table "decisions" (from rr helper)
        let mut b = rr(text, 0.7);
        b.record.table = "context".to_string();
        a.record.table = "decisions".to_string();
        let mut results = vec![a, b];
        collapse_near_duplicates(&mut results, &cfg);
        assert_eq!(results.len(), 2, "cross-table near-dups must not collapse");
    }

    #[test]
    fn collapse_near_duplicates_preserves_distinct_records() {
        let cfg = crate::scoring::DedupConfig {
            enabled: true,
            ..Default::default()
        };
        let mut results = vec![
            rr("Implemented SCIP code-graph ingest via prost protobuf parsing", 0.9),
            rr("Dependency doc memory pins versions from the lockfile closure", 0.8),
            rr("Entity extraction writes canonical_id and scoped aliases", 0.7),
        ];
        collapse_near_duplicates(&mut results, &cfg);
        assert_eq!(results.len(), 3, "distinct records must not collapse");
    }

    #[test]
    fn collapse_near_duplicates_skips_short_text() {
        // "same text" (9 chars) is below the default min_text_len (24), so even
        // identical short strings pass through untouched — SimHash is unreliable
        // on short text. With a low min_text_len they collapse.
        let strict = crate::scoring::DedupConfig {
            enabled: true,
            ..Default::default()
        };
        let mut a = vec![rr("same text", 0.9), rr("same text", 0.8)];
        collapse_near_duplicates(&mut a, &strict);
        assert_eq!(a.len(), 2, "short text must not be collapsed at default min_len");

        let lenient = crate::scoring::DedupConfig {
            enabled: true,
            min_text_len: 4,
            ..Default::default()
        };
        let mut b = vec![rr("same text", 0.9), rr("same text", 0.8)];
        collapse_near_duplicates(&mut b, &lenient);
        assert_eq!(b.len(), 1, "identical text collapses once long enough to fingerprint");
    }

    // ── Completeness k-widening (20.4) ──────────────────────────

    // A near-duplicate filler line long enough to clear WIDEN_MIN_KEPT_CHARS.
    const DUP_LINE: &str = "Use RRF fusion for recall because it is rank-based and robust to outliers";
    // High-entropy, distinct items (ids / codes / signatures) that share little
    // with the dup cluster — DEFLATE can't fold them into the kept redundancy,
    // so the pool ratio rises sharply when they sit past the cut.
    const DIVERSE_A: &str = "df9a1c3e-7b20-4f51-a8e2-0c6d9b1f4e77 E_TIMEOUT_4096 commit b3f7e2a quux::Zephyr<'x>";
    const DIVERSE_B: &str = "zx81 BBC micro 6502 assembly LDA #$FF STA $D020 raster interrupt vblank NMI handler";

    #[test]
    fn widen_target_fires_when_diverse_cluster_dropped() {
        // top_k=3, but the top 3 are near-identical restatements (highly
        // compressible) while a distinct, high-entropy cluster sits just past
        // the cut. The kept subset compresses far better than the full pool, so
        // k widens to recover the dropped cluster.
        let texts = vec![
            DUP_LINE.to_string(),
            DUP_LINE.to_string(),
            DUP_LINE.to_string(),
            DIVERSE_A.to_string(),
            DIVERSE_B.to_string(),
        ];
        let new_k = completeness_widen_target(&texts, 3, 0.15);
        assert!(
            new_k.is_some(),
            "kept set far more compressible than pool → expected widen"
        );
        let new_k = new_k.unwrap();
        assert!(new_k > 3, "widened k must exceed top_k (got {new_k})");
        // Bounded: ceil(3 * 1.5) = 5, capped at the 5 available candidates.
        assert!(new_k <= 5, "widen stays bounded by ceil(top_k*1.5) and pool size");
    }

    #[test]
    fn widen_glue_retains_diverse_item_via_record_text() {
        // End-to-end through the recall glue: build RecallResults the way the
        // recall path delivers them (sorted, post-dedup), run the widener, and
        // confirm the kept slice after truncation includes the diverse cluster
        // that a plain truncate(top_k) would have dropped.
        let mut results = vec![
            rr(DUP_LINE, 0.9),
            rr(DUP_LINE, 0.8),
            rr(DUP_LINE, 0.7),
            rr(DIVERSE_A, 0.6),
            rr(DIVERSE_B, 0.5),
        ];
        let cfg = crate::scoring::DedupConfig {
            completeness_widen: true,
            ..Default::default()
        };
        let mut k = 3usize;
        widen_k_for_completeness(&results, &mut k, &cfg);
        assert!(k > 3, "expected k to widen past the diverse-cluster cut");
        results.truncate(k);
        let kept_texts: Vec<String> = results
            .iter()
            .map(|r| crate::util::record_text(&r.record))
            .collect();
        assert!(
            kept_texts.iter().any(|t| t.contains("E_TIMEOUT_4096")),
            "the distinct high-entropy item must survive the widened cut"
        );
    }

    #[test]
    fn widen_target_noop_on_already_diverse_results() {
        // All four candidates are distinct prose — the kept top-k is no more
        // compressible than the pool, so no cluster was dropped: no-op.
        let texts = vec![
            "Implemented SCIP code-graph ingest via prost protobuf parsing and edge emission"
                .to_string(),
            "Dependency doc memory pins versions from the resolved lockfile closure on disk"
                .to_string(),
            "Entity extraction writes a canonical id alongside scoped per-language aliases"
                .to_string(),
            "Session checkpoint records replace the free-text session summary pattern entirely"
                .to_string(),
        ];
        assert_eq!(
            completeness_widen_target(&texts, 3, 0.15),
            None,
            "already-diverse top-k must not widen"
        );
    }

    #[test]
    fn widen_target_noop_when_no_extra_candidates() {
        // candidate_count <= top_k: nothing past the cut to recover.
        let texts = vec![DUP_LINE.to_string(), DUP_LINE.to_string()];
        assert_eq!(completeness_widen_target(&texts, 3, 0.15), None);
        assert_eq!(completeness_widen_target(&texts, 2, 0.15), None);
    }

    #[test]
    fn widen_target_noop_on_short_kept_text() {
        // Even a perfect compress-gap is ignored when the kept text is too
        // short for a DEFLATE ratio to mean anything (header overhead).
        let texts = vec![
            "a a a".to_string(),
            "a a a".to_string(),
            "a a a".to_string(),
            "completely distinct longer diverse content sitting just past the cut".to_string(),
        ];
        assert_eq!(
            completeness_widen_target(&texts, 3, 0.15),
            None,
            "short kept text must short-circuit before compressing"
        );
    }

    #[test]
    fn widen_glue_is_noop_when_config_disabled() {
        // Library default: completeness_widen=false → k is never touched, even
        // on a textbook diverse-cluster-dropped pool. Raw API result set
        // unchanged.
        let results = vec![
            rr(DUP_LINE, 0.9),
            rr(DUP_LINE, 0.8),
            rr(DUP_LINE, 0.7),
            rr(
                "Switched the storage backend to redb for ACID single-file durability \
                 with crash-safe write transactions and a custom edge-record layout",
                0.6,
            ),
        ];
        // Mirror recall: the widener only runs when the flag is on.
        let cfg = crate::scoring::DedupConfig::default();
        assert!(!cfg.completeness_widen, "default must be off");
        let mut k = 3usize;
        if cfg.completeness_widen {
            widen_k_for_completeness(&results, &mut k, &cfg);
        }
        assert_eq!(k, 3, "disabled config must never widen k");
    }

    #[test]
    fn insert_and_get() {
        let (db, _dir) = temp_db();
        let record = db.insert("sessions", json!({"summary": "test"})).unwrap();
        let fetched = db.get(&record.id).unwrap().unwrap();
        assert_eq!(fetched.data["summary"], "test");
    }

    // ---- — Extension registration ----

    struct StubExt {
        id: &'static str,
        prefixes: &'static [&'static str],
    }

    impl crate::extension::Extension for StubExt {
        fn id(&self) -> &str {
            self.id
        }
        fn table_prefixes(&self) -> &[&str] {
            self.prefixes
        }
    }

    #[test]
    fn extensions_empty_by_default() {
        let (db, _dir) = temp_db();
        assert!(db.extensions().is_empty());
    }

    #[test]
    fn register_extension_post_build() {
        let (db, _dir) = temp_db();
        assert!(db.extensions().is_empty());

        db.register_extension(Arc::new(StubExt {
            id: "rt",
            prefixes: &["_rt_"],
        }))
        .unwrap();
        assert_eq!(db.extensions().len(), 1);
        assert_eq!(db.extensions()[0].id(), "rt");

        // Duplicate id is rejected at runtime (error, not panic).
        let dup = db.register_extension(Arc::new(StubExt {
            id: "rt",
            prefixes: &["_other_"],
        }));
        assert!(dup.is_err());

        // Overlapping prefix is rejected.
        let overlap = db.register_extension(Arc::new(StubExt {
            id: "rt2",
            prefixes: &["_rt_sub"],
        }));
        assert!(overlap.is_err());
        assert_eq!(db.extensions().len(), 1);
    }

    #[test]
    fn drop_engine_companion_removes_orphan_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("m.axil");
        let companion = companion_path(&base, ".graph");
        std::fs::write(&companion, b"orphan").unwrap();

        // Role and bare suffix both resolve; the core file is never touched.
        let report = drop_engine_companion(&base, "graph").unwrap();
        assert_eq!(report.engine, "graph");
        assert_eq!(report.suffix, ".graph");
        assert!(report.existed);
        assert_eq!(report.bytes_freed, 6);
        assert!(!companion.exists());

        // Idempotent: re-dropping a missing companion is a no-op, not an error.
        let again = drop_engine_companion(&base, ".graph").unwrap();
        assert!(!again.existed);
        assert_eq!(again.bytes_freed, 0);

        // The "vec" suffix and "vector" role are aliases.
        assert_eq!(drop_engine_companion(&base, "vec").unwrap().engine, "vector");
        assert_eq!(drop_engine_companion(&base, "vector").unwrap().engine, "vector");

        // Unknown engines are rejected.
        assert!(drop_engine_companion(&base, "bogus").is_err());
    }

    #[test]
    fn with_extension_registers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.axil");
        let db = Axil::open(&path)
            .with_extension(StubExt {
                id: "stub",
                prefixes: &["_stub_"],
            })
            .build()
            .unwrap();
        assert_eq!(db.extensions().len(), 1);
        assert_eq!(db.extensions()[0].id(), "stub");
        assert_eq!(db.extensions()[0].table_prefixes(), &["_stub_"]);
    }

    #[test]
    fn with_extension_two_disjoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.axil");
        let db = Axil::open(&path)
            .with_extension(StubExt {
                id: "alpha",
                prefixes: &["_alpha_"],
            })
            .with_extension(StubExt {
                id: "beta",
                prefixes: &["_beta_"],
            })
            .build()
            .unwrap();
        assert_eq!(db.extensions().len(), 2);
    }

    #[test]
    #[should_panic(expected = "registered twice")]
    fn with_extension_rejects_duplicate_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.axil");
        let _ = Axil::open(&path)
            .with_extension(StubExt {
                id: "dup",
                prefixes: &["_a_"],
            })
            .with_extension(StubExt {
                id: "dup",
                prefixes: &["_b_"],
            });
    }

    #[test]
    #[should_panic(expected = "overlaps")]
    fn with_extension_rejects_overlapping_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.axil");
        let _ = Axil::open(&path)
            .with_extension(StubExt {
                id: "first",
                prefixes: &["_dep_"],
            })
            .with_extension(StubExt {
                id: "second",
                // `_dep_docs` starts with `_dep_`, so this overlaps.
                prefixes: &["_dep_docs"],
            });
    }

    #[test]
    fn prefix_overlaps_helper() {
        // Equal — overlap.
        assert!(prefix_overlaps("_dep_", "_dep_"));
        // One prefixes the other (both directions) — overlap.
        assert!(prefix_overlaps("_dep_", "_dep_docs"));
        assert!(prefix_overlaps("_dep_docs", "_dep_"));
        assert!(prefix_overlaps("_dep_", "_d"));
        assert!(prefix_overlaps("_d", "_dep_"));
        // Disjoint — no overlap.
        assert!(!prefix_overlaps("_dep_", "_scip_"));
        assert!(!prefix_overlaps("_dep_", "_idx_"));
    }

    #[test]
    fn delete_record() {
        let (db, _dir) = temp_db();
        let record = db.insert("sessions", json!({})).unwrap();
        assert!(db.delete(&record.id).unwrap());
        assert!(db.get(&record.id).unwrap().is_none());
    }

    #[test]
    fn update_record() {
        let (db, _dir) = temp_db();
        let record = db.insert("sessions", json!({"v": 1})).unwrap();
        let updated = db.update(&record.id, json!({"v": 2})).unwrap();
        assert_eq!(updated.data["v"], 2);
    }

    #[test]
    fn list_records() {
        let (db, _dir) = temp_db();
        db.insert("items", json!({"a": 1})).unwrap();
        db.insert("items", json!({"a": 2})).unwrap();
        db.insert("other", json!({"b": 1})).unwrap();
        let items = db.list("items").unwrap();
        assert_eq!(items.len(), 2);
    }

    #[test]
    #[allow(deprecated)]
    fn builder_methods_chainable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.axil");
        let db = Axil::open(&path).with_graph().build().unwrap();
        let _ = db.insert("test", json!({})).unwrap();
    }

    #[test]
    fn no_vector_index_returns_error() {
        let (db, _dir) = temp_db();
        let record = db.insert("test", json!({"text": "hello"})).unwrap();
        assert!(db.embed_field(&record.id, "text").is_err());
        assert!(db.similar_to_vector(&[1.0, 0.0], 5).is_err());
    }

    // ── QTC helpers ────────────────────────────────────────────────────

    fn bag_of_bytes(text: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; 8];
        for b in text.bytes() {
            v[usize::from(b % 8)] += 1.0;
        }
        v
    }

    /// Bag-of-bytes embedder that counts its batch calls.
    struct CountingEmbedder(std::sync::atomic::AtomicUsize);

    impl crate::plugin::TextEmbedder for CountingEmbedder {
        fn embed(&self, text: &str) -> Result<Vec<f32>> {
            Ok(bag_of_bytes(text))
        }

        fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            texts.iter().map(|t| self.embed(t)).collect()
        }
    }

    /// Bag-of-bytes embedder that refuses any text containing "poison", so a
    /// batch holding one fails as a whole.
    struct PoisonedEmbedder;

    impl crate::plugin::TextEmbedder for PoisonedEmbedder {
        fn embed(&self, text: &str) -> Result<Vec<f32>> {
            if text.contains("poison") {
                return Err(crate::error::AxilError::InvalidQuery(
                    "poisoned text".into(),
                ));
            }
            Ok(bag_of_bytes(text))
        }
    }

    fn qtc_results(texts: &[&str]) -> Vec<crate::scoring::RecallResult> {
        texts
            .iter()
            .enumerate()
            .map(|(i, t)| crate::scoring::RecallResult {
                record: Record::new("notes", json!({ "summary": t })),
                score: 0.1 * i as f32,
                explanation: crate::scoring::ScoreExplanation {
                    signals: Vec::new(),
                    summary: String::new(),
                    query_class: None,
                    best_chunk: None,
                    relevance: None,
                },
            })
            .collect()
    }

    /// The score query-time chunking gives `before` when its chunks are
    /// embedded in a call of their own, as they were before batching.
    fn qtc_score_per_record(
        before: &crate::scoring::RecallResult,
        query: &[f32],
        embedder: &dyn crate::plugin::TextEmbedder,
        qtc: &crate::scoring::QtcConfig,
    ) -> f32 {
        let text = crate::util::searchable_text(&before.record.data);
        if text.trim().is_empty() {
            return before.score;
        }
        let header = recall_unit_header(&before.record);
        let chunks: Vec<String> = chunk_by_chars(&text, qtc.chunk_chars, qtc.stride_chars)
            .iter()
            .map(|chunk| with_unit_header(&header, chunk))
            .collect();
        let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
        let Ok(vectors) = embedder.embed_batch(&refs) else {
            return before.score;
        };
        let q_norm = l2_norm(query);
        let best = vectors
            .iter()
            .map(|v| cosine(query, q_norm, v))
            .fold(0.0f32, f32::max);
        qtc.alpha * best + (1.0 - qtc.alpha) * before.score
    }

    #[test]
    fn query_time_chunks_are_embedded_in_one_call_with_the_same_scores() {
        // No vector index: every result has to be chunked at query time.
        let (db, _dir) = temp_db();
        let qtc = crate::scoring::QtcConfig {
            top_k: 20,
            chunk_chars: 40,
            stride_chars: 30,
            alpha: 0.7,
        };
        let texts = [
            "short text",
            "a much longer text that spans several chunks of forty characters each",
            "",
            "another record about chunks",
        ];
        let embedder = CountingEmbedder(std::sync::atomic::AtomicUsize::new(0));
        let query = crate::plugin::TextEmbedder::embed(&embedder, "chunk text").unwrap();

        let mut got = qtc_results(&texts);
        db.apply_query_time_chunks(&mut got, &query, &embedder, &qtc, &Default::default());
        assert_eq!(embedder.0.load(std::sync::atomic::Ordering::SeqCst), 1);

        for (got, before) in got.iter().zip(qtc_results(&texts)) {
            let expected = qtc_score_per_record(&before, &query, &embedder, &qtc);
            assert!(
                (got.score - expected).abs() < 1e-6,
                "{:?}: {} vs {expected}",
                before.record.data,
                got.score
            );
        }
    }

    #[test]
    fn a_failed_batch_rescores_the_other_results_one_at_a_time() {
        let (db, _dir) = temp_db();
        let qtc = crate::scoring::QtcConfig {
            top_k: 20,
            chunk_chars: 40,
            stride_chars: 30,
            alpha: 0.7,
        };
        let texts = [
            "short text",
            "a poison record that fails to embed",
            "a much longer text that spans several chunks of forty characters each",
            "another record about chunks",
        ];
        let query = bag_of_bytes("chunk text");

        let mut got = qtc_results(&texts);
        db.apply_query_time_chunks(&mut got, &query, &PoisonedEmbedder, &qtc, &Default::default());

        let before = qtc_results(&texts);
        assert_eq!(
            got[1].score, before[1].score,
            "the failed one is not blended"
        );
        for i in [0, 2, 3] {
            let expected = qtc_score_per_record(&before[i], &query, &PoisonedEmbedder, &qtc);
            assert_ne!(expected, before[i].score);
            assert!(
                (got[i].score - expected).abs() < 1e-6,
                "{}: {} vs {expected}",
                texts[i],
                got[i].score
            );
        }
    }

    #[test]
    fn a_unit_header_says_what_the_record_is_and_when() {
        let mut record = Record::new(
            "decisions",
            json!({
                "summary": "x",
                "files": ["src/db.rs", "src/util.rs"],
                "entities": ["Axil", "QTC"],
            }),
        );
        record.created_at = chrono::DateTime::parse_from_rfc3339("2026-03-12T09:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            recall_unit_header(&record),
            "decisions, 2026-03-12; files: src/db.rs, src/util.rs; entities: Axil, QTC"
        );
        record.data["event_time"] = json!("2025-12-01");
        record.data["files"] = json!(null);
        record.data["file"] = json!("README.md");
        assert_eq!(
            recall_unit_header(&record),
            "decisions, 2025-12-01; files: README.md; entities: Axil, QTC"
        );
        assert_eq!(with_unit_header("h", "piece"), "h\npiece");
    }

    #[test]
    fn chunk_by_chars_short_text_single_chunk() {
        let chunks = chunk_by_chars("short", 100, 50);
        assert_eq!(chunks, vec!["short".to_string()]);
    }

    #[test]
    fn chunk_by_chars_long_text_overlapping() {
        let text = "a".repeat(250);
        let chunks = chunk_by_chars(&text, 100, 75);
        // 250-char text with max=100, stride=75 → pos steps 0, 75, 150.
        // Windows: [0..100], [75..175], [150..250]. Last one hits EOF so
        // the loop exits before stepping to 225.
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 100);
        assert_eq!(chunks[1].len(), 100);
        assert_eq!(chunks[2].len(), 100);
    }

    #[test]
    fn chunk_by_chars_respects_utf8_boundaries() {
        // Emoji is 4 bytes; splitting mid-codepoint would panic in from_utf8.
        let text = "ab🦀cd🦀ef🦀gh".repeat(10);
        let chunks = chunk_by_chars(&text, 15, 10);
        // If boundaries are respected, every chunk is valid UTF-8 (implicit
        // in the &str return; panic would fire in the allocator otherwise).
        assert!(!chunks.is_empty());
        for chunk in &chunks {
            assert!(chunk.chars().count() > 0);
        }
    }

    #[test]
    fn chunk_by_chars_empty_or_zero_max() {
        assert!(chunk_by_chars("", 100, 50).is_empty());
        assert!(chunk_by_chars("hello", 0, 10).is_empty());
    }

    #[test]
    fn cosine_orthogonal_is_zero() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        let na = l2_norm(&a);
        assert!(cosine(&a, na, &b).abs() < 1e-6);
    }

    #[test]
    fn cosine_identical_is_one() {
        let a = vec![0.6, 0.8, 0.0];
        let na = l2_norm(&a);
        assert!((cosine(&a, na, &a) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_handles_zero_norm_safely() {
        let a = vec![0.0, 0.0, 0.0];
        let b = vec![1.0, 0.0, 0.0];
        // Zero-norm query → 0.0 (not NaN).
        assert_eq!(cosine(&a, 0.0, &b), 0.0);
        // Zero-norm record → 0.0 (not NaN).
        assert_eq!(cosine(&b, l2_norm(&b), &a), 0.0);
    }

    // ── Identifier-aware RRF tilt toward FTS (20.5) ─────────────

    /// A minimal, query-aware in-test FTS index, so the fusion path can be
    /// exercised deterministically without pulling in the tantivy-backed engine.
    /// Records are registered with their text; `search_text` scores each by the
    /// count of query terms it contains and returns the term-matched records in
    /// descending score order — a coarse but realistic BM25 stand-in. This lets
    /// a single fixture serve both the identifier query (exact token → only the
    /// exact record matches) and a natural-language query (its words match the
    /// other record), the way a real FTS would.
    struct StubFts {
        docs: std::sync::Mutex<Vec<(RecordId, String)>>,
    }

    impl StubFts {
        fn new(docs: Vec<(RecordId, String)>) -> Self {
            Self {
                docs: std::sync::Mutex::new(docs),
            }
        }
    }

    impl crate::plugin::Engine for StubFts {
        fn name(&self) -> &str {
            "stub-fts"
        }
        fn capabilities(&self) -> Vec<crate::plugin::Capability> {
            vec![crate::plugin::Capability::FullTextSearch]
        }
        fn on_record_insert(&self, _record: &Record) -> Result<()> {
            Ok(())
        }
        fn on_record_delete(&self, _id: &RecordId) -> Result<()> {
            Ok(())
        }
    }

    impl crate::plugin::SearchIndex for StubFts {
        fn index_text(&self, _id: &RecordId, _field: &str, _text: &str) -> Result<()> {
            Ok(())
        }
        fn search_text(&self, query: &str, limit: usize) -> Result<Vec<(RecordId, f32)>> {
            let terms: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
            let docs = self.docs.lock().unwrap();
            let mut scored: Vec<(RecordId, f32)> = docs
                .iter()
                .filter_map(|(id, text)| {
                    let lower = text.to_lowercase();
                    let hits = terms.iter().filter(|t| lower.contains(t.as_str())).count();
                    if hits == 0 {
                        None
                    } else {
                        Some((id.clone(), hits as f32))
                    }
                })
                .collect();
            // Stable sort by score desc; ties keep registration order, so the
            // first-registered doc holds FTS rank 0 on equal term counts.
            scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            scored.truncate(limit);
            Ok(scored)
        }
    }

    /// Build a DB with two records and a query-aware stub FTS. `id_exact` carries
    /// a UUID token; `id_recent` is created *more recently* (recency-favored) and
    /// carries distinctive natural-language words. The UUID also appears verbatim
    /// in `id_recent`'s text so that, for the identifier query, BOTH records are
    /// FTS candidates and `id_recent` would otherwise win on recency under pure
    /// RRF — the tilt is what promotes the exact rank-0 FTS hit (`id_exact`).
    fn fts_tilt_fixture() -> (Axil, RecordId, RecordId) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tilt.axil");
        const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

        let id_exact;
        let id_recent;
        let exact_text;
        let recent_text;
        {
            let db = Axil::open(&path).build().unwrap();
            // Exact record: leads with the UUID, inserted FIRST (older).
            exact_text = format!("Auth bug {UUID}");
            let exact = db
                .insert("decisions", json!({ "summary": exact_text }))
                .unwrap();
            id_exact = exact.id.clone();
            std::thread::sleep(std::time::Duration::from_millis(5));
            // Recent record: ALSO mentions the UUID (so the bare-UUID query has
            // the SAME term count for both → equal keyword_match), but is newer
            // so recency favors it. Under pure RRF (rrf weight 0, no vector
            // index) recency breaks the tie and this newer record wins; the
            // identifier tilt — which keys off FTS *rank*, where the exact record
            // sits at rank 0 — must override that. It also carries distinctive NL
            // words for the natural-language query.
            recent_text = format!("Newer deployment cadence note, see {UUID}");
            let recent = db
                .insert("decisions", json!({ "summary": recent_text }))
                .unwrap();
            id_recent = recent.id.clone();
        }

        let fts = std::sync::Arc::new(StubFts::new(vec![
            (id_exact.clone(), exact_text),
            (id_recent.clone(), recent_text),
        ]));
        let db = Axil::open(&path).with_fts_index(fts).build().unwrap();
        // Keep the dir alive for the db's lifetime by leaking it — the test
        // process tears down immediately after, so the bounded leak is fine.
        std::mem::forget(dir);
        (db, id_exact, id_recent)
    }

    #[test]
    fn identifier_query_ranks_exact_fts_hit_first() {
        let (db, id_exact, id_recent) = fts_tilt_fixture();

        // Identifier query (the UUID itself) → tilt fires, exact FTS hit wins.
        let results = db
            .recall(
                "550e8400-e29b-41d4-a716-446655440000",
                5,
                Some(crate::scoring::RecallConfig::default()),
            )
            .unwrap();
        assert!(!results.is_empty(), "identifier recall returned nothing");
        assert_eq!(
            results[0].record.id, id_exact,
            "identifier tilt did not rank the exact FTS hit first; \
             got {:?}",
            results[0].record.id
        );
        // The tilt is recorded on the winning result's explanation.
        assert!(
            results[0]
                .explanation
                .signals
                .iter()
                .any(|(name, v)| name == "fts_identifier_tilt" && *v > 0.0),
            "fts_identifier_tilt signal missing from explanation"
        );
        assert_eq!(
            results[0].explanation.query_class.as_deref(),
            Some("identifier:uuid"),
            "query_class not surfaced in explanation"
        );
        let _ = id_recent;
    }

    #[test]
    fn natural_language_query_is_unaffected_by_tilt() {
        let (db, id_exact, id_recent) = fts_tilt_fixture();

        // Same corpus, but a natural-language query → NO tilt. With rrf weight 0
        // and no vector index, recency dominates, so the newer record wins and
        // the tilt signal is absent.
        let results = db
            .recall(
                "deployment cadence note",
                5,
                Some(crate::scoring::RecallConfig::default()),
            )
            .unwrap();
        assert!(!results.is_empty(), "NL recall returned nothing");
        assert_eq!(
            results[0].record.id, id_recent,
            "natural-language ranking should be recency-led (unchanged), \
             but got {:?}",
            results[0].record.id
        );
        // No identifier tilt anywhere in the NL result set.
        for r in &results {
            assert!(
                !r.explanation
                    .signals
                    .iter()
                    .any(|(name, _)| name == "fts_identifier_tilt"),
                "fts_identifier_tilt must not appear for a natural-language query"
            );
            assert_eq!(
                r.explanation.query_class.as_deref(),
                Some("natural-language"),
                "NL query_class not surfaced"
            );
        }
        let _ = id_exact;
    }

    #[cfg(feature = "event-log")]
    mod event_log {
        use super::*;

        #[test]
        fn off_by_default_captures_nothing() {
            let (db, _dir) = temp_db();
            // Even an allowlisted write is a no-op while the log is disabled.
            db.insert("_checkpoint_records", json!({"goal": "x"}))
                .unwrap();
            assert_eq!(db.event_log_len().unwrap(), 0);
            assert!(db.recall_delta(None, None, 50).unwrap().is_empty());
        }

        #[test]
        fn captures_allowlisted_underscore_table_events() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);

            // Checkpoint write — an allowlisted `_`-prefixed table the plain
            // audit log would skip.
            db.insert("_checkpoint_records", json!({"goal": "ship T14"}))
                .unwrap();
            // Belief revision — also `_`-prefixed.
            db.insert("_beliefs", json!({"statement": "x", "doubted": true}))
                .unwrap();
            // An ordinary write is NOT captured.
            db.insert("notes", json!({"text": "noise"})).unwrap();

            let events = db.recall_delta(None, None, 50).unwrap();
            let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
            assert!(kinds.contains(&crate::event_log::kind::CHECKPOINT_WRITTEN));
            assert!(kinds.contains(&crate::event_log::kind::BELIEF_REVISED));
            assert_eq!(events.len(), 2, "ordinary `notes` write must not be captured");
        }

        #[test]
        fn captures_decision_superseded_and_error_fixed() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);

            let dec = db
                .insert("decisions", json!({"summary": "old"}))
                .unwrap();
            // Mark it superseded via update → decision-superseded.
            db.update(&dec.id, json!({"summary": "old", "_superseded": true}))
                .unwrap();
            // An error with a fix → error-fixed.
            db.insert("errors", json!({"error": "boom", "fix": "patch"}))
                .unwrap();

            let events = db.recall_delta(None, None, 50).unwrap();
            let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
            assert!(kinds.contains(&crate::event_log::kind::DECISION_SUPERSEDED));
            assert!(kinds.contains(&crate::event_log::kind::ERROR_FIXED));
        }

        #[test]
        fn recall_delta_returns_only_post_cursor_events() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);

            for i in 0..5 {
                db.insert("errors", json!({"error": format!("e{i}"), "fix": "f"}))
                    .unwrap();
            }
            let all = db.recall_delta(None, None, 50).unwrap();
            assert_eq!(all.len(), 5);

            // Resume strictly after the 2nd event → events 3,4,5.
            let cursor = all[1].cursor.clone();
            let rest = db.recall_delta(Some(&cursor), None, 50).unwrap();
            assert_eq!(rest.len(), 3);
            assert_eq!(rest[0].cursor, all[2].cursor);
            // Every returned cursor is strictly greater than the resume cursor.
            for e in &rest {
                assert!(e.cursor > cursor);
            }
        }

        #[test]
        fn recall_delta_respects_exclude_agent() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);

            db.insert("errors", json!({"error": "a", "fix": "f", "_agent_id": "agent-a"}))
                .unwrap();
            db.insert("errors", json!({"error": "b", "fix": "f", "_agent_id": "agent-b"}))
                .unwrap();
            db.insert("errors", json!({"error": "c", "fix": "f", "_agent_id": "agent-a"}))
                .unwrap();

            // Excluding agent-a leaves only agent-b's single event.
            let filtered = db.recall_delta(None, Some("agent-a"), 50).unwrap();
            assert_eq!(filtered.len(), 1);
            assert_eq!(filtered[0].agent_id.as_deref(), Some("agent-b"));

            // No exclusion → all three.
            assert_eq!(db.recall_delta(None, None, 50).unwrap().len(), 3);
        }

        #[test]
        fn event_log_setting_loads_from_axil_toml() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("axil.toml"),
                "[healing]\nevent_log = true\n",
            )
            .unwrap();
            let db = Axil::open(dir.path().join("test.axil")).build().unwrap();
            assert!(
                db.event_log_enabled(),
                "every open path must honor the file"
            );
            db.insert("errors", json!({"error": "boom", "fix": "patch"}))
                .unwrap();
            assert_eq!(db.event_log_len().unwrap(), 1);

            // The setter still overrides the file.
            db.set_event_log_enabled(false);
            assert!(!db.event_log_enabled());

            // Control: no config, no event log.
            let (plain, _plain_dir) = temp_db();
            assert!(!plain.event_log_enabled());
        }

        #[test]
        fn delta_page_cursor_advances_past_an_excluded_run() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);

            // Agent A writes a long burst, then agent B writes once.
            for i in 0..300 {
                db.insert(
                    "errors",
                    json!({"error": format!("a{i}"), "fix": "f", "_agent_id": "agent-a"}),
                )
                .unwrap();
            }
            db.insert(
                "errors",
                json!({"error": "b", "fix": "f", "_agent_id": "agent-b"}),
            )
            .unwrap();

            // Agent A pulls excluding itself: B's event must be reachable, not
            // hidden behind a window of A's own events.
            let mut cursor: Option<String> = None;
            let mut seen = Vec::new();
            for _ in 0..10 {
                let page = db
                    .recall_delta_page(cursor.as_deref(), Some("agent-a"), 50)
                    .unwrap();
                seen.extend(page.events);
                match page.next_cursor {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
            assert_eq!(seen.len(), 1, "agent B's event must surface exactly once");
            assert_eq!(seen[0].agent_id.as_deref(), Some("agent-b"));

            // Caught up: nothing new was scanned, so there is no new cursor.
            let tail = db
                .recall_delta_page(cursor.as_deref(), Some("agent-a"), 50)
                .unwrap();
            assert!(tail.events.is_empty());
            assert_eq!(tail.next_cursor, None);
        }

        #[test]
        fn internal_supersede_and_auto_doubt_are_logged_once() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);
            let old = db
                .insert("decisions", json!({"summary": "use REST"}))
                .unwrap();
            let new = db
                .insert("decisions", json!({"summary": "use gRPC"}))
                .unwrap();
            assert!(db.mark_superseded(&old.id, &new, None).unwrap());

            // An unrelated later update of the superseded record, and of a
            // fixed error, must not re-log their events.
            let mut data = db.get(&old.id).unwrap().unwrap().data;
            data["_access_count"] = json!(2);
            db.update(&old.id, data).unwrap();
            let err = db
                .insert("errors", json!({"error": "boom", "fix": "patch"}))
                .unwrap();
            let mut data = err.data.clone();
            data["_near_duplicate_of"] = json!(old.id.to_string());
            db.update(&err.id, data).unwrap();

            // Deleting a source entity fact auto-doubts its consolidated belief.
            let fact = db
                .insert("_entities", json!({"entity": "svc", "fact": "port 8080"}))
                .unwrap();
            db.insert(
                "_beliefs",
                json!({"statement": "svc runs on 8080", "entity": "svc", "source": "consolidated"}),
            )
            .unwrap();
            db.delete(&fact.id).unwrap();

            let kinds: Vec<String> = db
                .recall_delta(None, None, 50)
                .unwrap()
                .into_iter()
                .map(|e| e.kind)
                .collect();
            let count = |k: &str| kinds.iter().filter(|x| x.as_str() == k).count();
            assert_eq!(
                count(crate::event_log::kind::DECISION_SUPERSEDED),
                1,
                "{kinds:?}"
            );
            assert_eq!(count(crate::event_log::kind::ERROR_FIXED), 1, "{kinds:?}");
            assert_eq!(
                count(crate::event_log::kind::BELIEF_REVISED),
                1,
                "{kinds:?}"
            );
        }

        #[test]
        fn cursor_is_monotonic_across_same_millisecond_writes() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);

            // A tight insert loop forces many same-millisecond commits; the
            // cursors must still be strictly increasing in commit order.
            for i in 0..200 {
                db.insert("errors", json!({"error": format!("e{i}"), "fix": "f"}))
                    .unwrap();
            }
            let events = db.recall_delta(None, None, 1000).unwrap();
            assert_eq!(events.len(), 200);
            for w in events.windows(2) {
                assert!(
                    w[0].cursor < w[1].cursor,
                    "cursor not monotonic: {} should be < {}",
                    w[0].cursor,
                    w[1].cursor
                );
            }
        }

        #[test]
        fn trim_keeps_newest_within_bound() {
            let (db, _dir) = temp_db();
            db.set_event_log_enabled(true);
            for i in 0..10 {
                db.insert("errors", json!({"error": format!("e{i}"), "fix": "f"}))
                    .unwrap();
            }
            assert_eq!(db.event_log_len().unwrap(), 10);
            db.trim_event_log(4).unwrap();
            assert_eq!(db.event_log_len().unwrap(), 4);
            // Trimming evicts the oldest, so the surviving events are the newest 4.
            let remaining = db.recall_delta(None, None, 50).unwrap();
            assert_eq!(remaining.len(), 4);
        }
    }

    /// Builder-level encryption wiring (`encryption` feature). Storage-level
    /// sealing is covered in `storage.rs`; these prove `AxilBuilder::with_cipher`
    /// actually threads the cipher into the core store, so a full `Axil` opened
    /// through the builder round-trips — the integration the CLI/MCP rely on.
    #[cfg(feature = "encryption")]
    mod encryption {
        use super::*;
        use crate::crypto::Cipher;

        fn key_a() -> Cipher {
            Cipher::from_key_bytes(&[7u8; 32]).unwrap()
        }
        fn key_b() -> Cipher {
            Cipher::from_key_bytes(&[9u8; 32]).unwrap()
        }

        /// insert through a cipher-attached builder → reopen with the same key →
        /// the record reads back as plaintext.
        #[test]
        fn builder_round_trips_through_cipher() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("enc.axil");

            // Scoped so the writer handle drops (releasing the single-writer
            // lock) before we reopen the same file below.
            let id = {
                let db = Axil::open(&path).with_cipher(key_a()).build().unwrap();
                db.insert("secrets", json!({"summary": "classified"}))
                    .unwrap()
                    .id
            };

            let db = Axil::open(&path).with_cipher(key_a()).build().unwrap();
            let fetched = db.get(&id).unwrap().unwrap();
            assert_eq!(fetched.data["summary"], "classified");
            assert_eq!(fetched.table, "secrets");
        }

        /// A builder with no cipher cannot read a body that a cipher-attached
        /// builder wrote — proves the builder genuinely encrypted on disk
        /// (the wiring is not a silent no-op).
        #[test]
        fn cleartext_builder_cannot_read_encrypted_db() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("enc.axil");
            let id = {
                let db = Axil::open(&path).with_cipher(key_a()).build().unwrap();
                db.insert("secrets", json!({"summary": "needle-xyz"}))
                    .unwrap()
                    .id
            };

            // Reopen with NO cipher: the sealed body fails to deserialize as a
            // cleartext record, so `get` surfaces an error rather than plaintext.
            let db = Axil::open(&path).build().unwrap();
            assert!(db.get(&id).is_err());
        }

        /// Wrong key fails loud rather than returning corrupt or partial data.
        #[test]
        fn wrong_key_builder_fails_to_read() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("enc.axil");
            let id = {
                let db = Axil::open(&path).with_cipher(key_a()).build().unwrap();
                db.insert("secrets", json!({"summary": "classified"}))
                    .unwrap()
                    .id
            };

            let db = Axil::open(&path).with_cipher(key_b()).build().unwrap();
            assert!(db.get(&id).is_err());
        }
    }
}
