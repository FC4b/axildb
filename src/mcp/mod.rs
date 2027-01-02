//! MCP (Model Context Protocol) server for Axil.
//!
//! Implements a JSON-RPC 2.0 server over stdin/stdout, following the MCP specification.
//! The server exposes Axil database operations as MCP tools that can be called by
//! Claude Code and other MCP-compatible clients.
//!
//! # Protocol
//!
//! - Transport: stdin/stdout, newline-delimited JSON-RPC messages
//! - Lifecycle: `initialize` -> `initialized` notification -> tool calls -> `shutdown`
//! - Server capabilities: `{"tools": {}}`
//! - Tool profile: [`ToolProfile::Core`] by default, [`ToolProfile::Full`] on request

#[cfg(all(feature = "files", feature = "fts", feature = "vector"))]
mod files;
pub mod profile;
pub mod protocol;
pub mod tools;

pub use profile::{ToolProfile, CORE_TOOLS};

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::{Adapter, Axil, AxilError, Protocol};

use protocol::{
    InitializeResult, JsonRpcRequest, JsonRpcResponse, ServerCapabilities, ServerInfo,
    ToolCallResult, ToolDefinition, ToolsCapability, ToolsListResult, INTERNAL_ERROR,
    INVALID_PARAMS,
    METHOD_NOT_FOUND, PARSE_ERROR,
};

/// Top-level routing guidance returned in the `initialize` response so the
/// client surfaces it to the model once per session. The tool surface overlaps
/// by design (code lookups vs memory recall vs session resume); without a map
/// the agent pays selection cost and mis-picks. Keep this terse — it ships on
/// every session init, not per call.
const SERVER_INSTRUCTIONS: &str = "\
Axil is the agent's persistent memory + code index for this project. Routing:
- Code: \"where/how is X\", or before editing a file/symbol → `code_context` (task-scoped bundle) or `code_search` (locate symbols). Prefer these over recall for code.
- Memory: past decisions, errors, or context → `recall`; expand one hit with `get <id>`. Time-scoped history → `query_history`.
- Write what the next session would have to find out again, not answers to questions: a decision → `remember_decision`; a bug+fix → `remember_error`, then `resolve_error` once it is fixed; a preference → `set_preference`; anything else → `store`.
- Resume a session → `boot` (recent decisions, errors, checkpoint). Graph link between records → `link`.";

/// The routing guidance for the core profile: the same map, naming only the
/// tools that profile serves, plus how to get the rest.
const CORE_SERVER_INSTRUCTIONS: &str = "\
Axil is the agent's persistent memory + code index for this project. Routing:
- Code: \"where/how is X\", or before editing a file/symbol → `code_search`. Prefer it over recall for code.
- Memory: past decisions, errors, or context → `recall` (exact words: `search`); expand one hit with `get <id>`.
- Write what the next session would have to find out again, not answers to questions: a decision → `remember_decision`; a bug+fix → `remember_error`, then `resolve_error` once it is fixed; anything else → `store`.
- Resume a session → `boot` (recent decisions, errors, checkpoint).";

/// Closing lines of the core-profile guidance: the checkpoint write (only when
/// the Extension that serves it is compiled in) and the way to the full set.
#[cfg(feature = "checkpoint")]
const CORE_CHECKPOINT_LINE: &str =
    "\n- End of a task → `checkpoint` (goal, state, next steps), replayed by the next `boot`.";
#[cfg(not(feature = "checkpoint"))]
const CORE_CHECKPOINT_LINE: &str = "";
const CORE_FULL_PROFILE_LINE: &str = "\nThis is the core tool set; the server started with `--tools full` also serves code_context, query_history, link, list, query and the rest.";

/// The `initialize` instructions for `profile`.
fn server_instructions(profile: ToolProfile) -> String {
    match profile {
        ToolProfile::Full => SERVER_INSTRUCTIONS.to_string(),
        ToolProfile::Core => {
            format!("{CORE_SERVER_INSTRUCTIONS}{CORE_CHECKPOINT_LINE}{CORE_FULL_PROFILE_LINE}")
        }
    }
}

/// Resolve the embedding model for `db_path` from the project's `axil.toml`,
/// falling back to BgeSmall when no config is present. Mirrors the CLI's
/// `resolve_embedding_model` so MCP and CLI agree on which model to load.
#[cfg(feature = "embed")]
fn resolve_embedding_model(db_path: &std::path::Path) -> crate::vector::models::EmbeddingModel {
    let dir = db_path.parent().unwrap_or(std::path::Path::new("."));
    if let Ok(config) = crate::load_config_from(dir) {
        if let Some(name) = config.database.embedding_model.as_deref() {
            if let Some(model) = crate::vector::models::EmbeddingModel::from_config_name(name) {
                return model;
            }
        }
    }
    crate::vector::models::EmbeddingModel::BgeSmall
}

/// Detect plugin companion files at `path` and attach each one whose
/// on-disk state is present. Mirrors the CLI's `attach_detected_engines`
/// helper so MCP clients get the same set of retrieval/graph/FTS
/// capabilities that `axil recall` / `axil search` / `axil link` use.
///
/// Gated by the optional features (`vector`, `graph`, `fts`) so a
/// minimal build that disables all three still compiles and just ships a
/// CRUD-only MCP surface.
pub(crate) fn attach_detected_engines(
    #[allow(unused_mut)] mut builder: crate::AxilBuilder,
) -> anyhow::Result<crate::AxilBuilder> {
    #[allow(unused)]
    let path = builder.path().to_path_buf();
    // Config (from the db dir) governs which Engines attach (`[engines]
    // disabled`) and which Extensions register (`[extensions] disabled`) —
    // identical to the CLI's `attach_detected_engines`, so MCP and CLI expose
    // the same engine set for the same DB.
    let config = path
        .parent()
        .and_then(|dir| crate::load_config_from(dir).ok())
        .unwrap_or_default();

    #[cfg(feature = "vector")]
    {
        use crate::vector::AxilBuilderVectorExt;
        // Register the named-vector-space factory unconditionally so the
        // `add_vector` / `similar` tools can target named spaces even when the
        // default store is absent. Additive — existing vector paths unchanged.
        builder = crate::vector::with_vector_spaces(builder);
        if !config.is_engine_disabled("vec") {
            // Same probe contract as the CLI: a dirty store is repaired, a busy
            // one is an error the caller can retry, and anything else is
            // recorded as degraded instead of silently skipped.
            match crate::vector::probe_vector_store(&path) {
                Ok(crate::vector::VectorStoreProbe::Missing) => {}
                Ok(crate::vector::VectorStoreProbe::Ready { repaired, .. }) => {
                    if repaired {
                        eprintln!(
                            "axil-mcp: vector store {} was not closed cleanly; repaired it",
                            crate::vector::vector_db_path(&path).display()
                        );
                    }
                    // When `embed` is on, load the embedder so `db.recall()` and
                    // auto-embed-on-insert work end-to-end. Resolve the model from
                    // the same `axil.toml` the CLI uses so MCP and CLI agree on
                    // which model to load — hard-coding BgeSmall would break any
                    // DB built with nomic/bge-base/bge-m3/custom. A store holding
                    // another model's vectors comes back detached and recorded as
                    // degraded, as in the CLI, rather than as an error.
                    #[cfg(feature = "embed")]
                    {
                        // `with_embedder_model` consumes the builder, so the
                        // fallback starts from a fresh one; both re-register
                        // the named-space factory added above.
                        let model = resolve_embedding_model(&path);
                        let with_embed =
                            crate::vector::with_vector_spaces(crate::Axil::open(&path))
                                .with_embedder_model(model.clone());
                        builder = match with_embed {
                            Ok(b) => b,
                            Err(e) => {
                                eprintln!(
                                    "axil-mcp: warning: embedder not attached ({e}); \
                                     recall cannot embed queries and runs keyword-only"
                                );
                                // The store without the model, checked against
                                // the model as the CLI's raw vector commands
                                // check it: a store of another model's is
                                // refused, not attached raw.
                                crate::vector::with_model_store(
                                    crate::vector::with_vector_spaces(crate::Axil::open(&path)),
                                    &model,
                                )?
                            }
                        };
                    }
                    #[cfg(not(feature = "embed"))]
                    {
                        builder = builder.with_vector_auto()?;
                    }
                }
                Err(e) if e.is_busy() => {
                    return Err(anyhow::Error::new(e).context("vector store is busy"));
                }
                Err(e) => {
                    let degraded = crate::vector::vector_store_unavailable(&path, &e);
                    eprintln!(
                        "axil-mcp: warning: {}. Fix: {}",
                        degraded.summary(),
                        degraded.fix
                    );
                    builder = builder.with_degraded_engine(degraded);
                }
            }
        }
    }

    #[cfg(feature = "graph")]
    {
        use crate::graph::AxilBuilderGraphExt;
        if !config.is_engine_disabled("graph") && crate::graph::has_graph_store(&path) {
            builder = builder.with_graph_engine()?;
        }
    }

    #[cfg(feature = "timeseries")]
    {
        use crate::timeseries::AxilBuilderTimeSeriesExt;
        if !config.is_engine_disabled("ts") && crate::timeseries::has_timeseries_store(&path) {
            builder = builder.with_timeseries_engine()?;
        }
    }

    #[cfg(feature = "fts")]
    {
        use crate::fts::AxilBuilderFtsExt;
        if !config.is_engine_disabled("fts") && crate::fts::has_fts_store(&path) {
            builder = builder.with_fts_engine()?;
        }
    }

    // Register every enabled built-in Extension from the central bundle so the
    // MCP `dispatch_mcp` route finds them (`deps_status` flows through
    // DocsExtension::handle_mcp; checkpoint tools route through
    // CheckpointExtension). One registration site shared with the CLI + audit,
    // with the `[extensions] disabled` filter applied centrally.
    builder = crate::bundle::register_builtin_extensions(builder, &config);

    Ok(builder)
}

/// Where a server's requests get the database from.
#[derive(Clone)]
enum Source {
    /// A handle that stays open as long as the server.
    Held(Arc<Axil>),
    /// A handle for the requests that run now ([`McpServer::on_demand`]).
    OnDemand(Arc<OnDemand>),
}

impl Source {
    /// Run `f` on the database, opening it first where no handle is held.
    fn with_db<T>(&self, f: impl FnOnce(&Axil) -> T) -> anyhow::Result<T> {
        match self {
            Source::Held(db) => Ok(f(db)),
            Source::OnDemand(source) => {
                let request = source.enter()?;
                let db = request.db.as_ref();
                Ok(f(db.expect("the handle of a request that runs")))
            }
        }
    }
}

/// A database that is open only while a request uses it.
struct OnDemand {
    open: Box<dyn Fn() -> anyhow::Result<Arc<Axil>> + Send + Sync>,
    closed: Box<dyn Fn() + Send + Sync>,
    now: Mutex<OpenNow>,
}

#[derive(Default)]
struct OpenNow {
    db: Option<Arc<Axil>>,
    users: usize,
}

impl OnDemand {
    /// The database for one request. Requests that overlap share one handle;
    /// the lock is held while it opens, so the others wait for it.
    fn enter(&self) -> anyhow::Result<InUse<'_>> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let db = match &now.db {
            Some(db) => db.clone(),
            None => {
                // What opening it took from others is given back either way.
                let opened = (self.open)().inspect_err(|_| (self.closed)())?;
                now.db.insert(opened).clone()
            }
        };
        now.users += 1;
        Ok(InUse {
            db: Some(db),
            source: self,
        })
    }

    /// A request has ended: close the database unless another one uses it.
    fn leave(&self) {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        now.users -= 1;
        if now.users > 0 {
            return;
        }
        match now.db.take().map(Arc::try_unwrap) {
            Some(Ok(db)) => {
                drop(db);
                (self.closed)();
            }
            // Something else still uses it, so its lock stays taken: the next
            // request has to go on with this handle.
            Some(Err(db)) => now.db = Some(db),
            None => {}
        }
    }
}

/// One request's use of an [`OnDemand`] database. The last one to end closes
/// it, also when its handler panicked.
struct InUse<'a> {
    /// Always there until it is dropped.
    db: Option<Arc<Axil>>,
    source: &'a OnDemand,
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        // This handle goes first: the last one there is can be closed.
        self.db = None;
        self.source.leave();
    }
}

/// MCP server wrapping an Axil database.
///
/// Holds an `Arc<Axil>` so the same database can be shared with other Adapters
/// in-process (the [`Adapter`] contract). [`McpServer::new`] keeps the original
/// owned-`Axil` constructor working by wrapping it. [`McpServer::on_demand`]
/// holds none between requests, for a database that other processes use too.
///
/// Every constructor serves [`ToolProfile::Core`]; call
/// [`McpServer::with_tool_profile`] for the full tool set.
pub struct McpServer {
    source: Source,
    profile: ToolProfile,
}

impl McpServer {
    /// Create a new MCP server backed by the given Axil database.
    pub fn new(db: Axil) -> Self {
        Self::from_arc(Arc::new(db))
    }

    /// Serve `profile` instead of the default [`ToolProfile::Core`].
    pub fn with_tool_profile(mut self, profile: ToolProfile) -> Self {
        self.profile = profile;
        self
    }

    /// The tool profile this server lists and accepts.
    pub fn tool_profile(&self) -> ToolProfile {
        self.profile
    }

    /// Create an MCP server over an already-shared database handle — the path
    /// the [`McpAdapter`] uses so several Adapters can share one `Axil`.
    ///
    /// Unlike [`McpServer::open`], this trusts the caller's handle as-is: it does
    /// **not** attach engines or register built-in/WASM Extensions. The caller is
    /// responsible for building a fully-configured `Axil` (as the CLI's `mcp`
    /// command does via `attach_detected_engines` + `register_installed_plugins`
    /// before binding) — otherwise tools that need a missing engine/extension
    /// return errors and plugin tools are absent from `tools/list`.
    pub fn from_arc(db: Arc<Axil>) -> Self {
        Self::from_source(Source::Held(db))
    }

    fn from_source(source: Source) -> Self {
        Self {
            source,
            profile: ToolProfile::default(),
        }
    }

    /// Create an MCP server that has the database open only while it answers a
    /// request, by calling `open`, and calls `closed` each time it has closed it.
    ///
    /// One process can have a database open, and an agent keeps its MCP servers
    /// running for the whole session. A server that held the database that long
    /// would lock out everything else the session starts: the hooks, and the
    /// `axil` commands the agent runs in its shell.
    ///
    /// `open` builds a fully configured handle, as for [`McpServer::from_arc`],
    /// and waits for a busy database as long as a client may be kept waiting.
    /// When it fails, a tool call answers with its error, and `closed` is called
    /// too, to give back what `open` took on its way.
    pub fn on_demand(
        open: impl Fn() -> anyhow::Result<Arc<Axil>> + Send + Sync + 'static,
        closed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::from_source(Source::OnDemand(Arc::new(OnDemand {
            open: Box::new(open),
            closed: Box::new(closed),
            now: Mutex::default(),
        })))
    }

    /// Open a database at the given path and create an MCP server, which keeps
    /// it open.
    ///
    /// Attaches every companion plugin that has on-disk state:
    /// - `*.axil.vec` → vector plugin (with embedder when the `embed`
    ///   feature is enabled and a model is resolvable)
    /// - `*.axil.graph` → graph plugin
    /// - `*.axil.fts/` → FTS plugin
    ///
    /// Missing companions are silently skipped — tools that require an
    /// absent plugin return a structured error at call time instead of
    /// failing at open.
    ///
    /// Handle settings from the database directory's `axil.toml` (such as
    /// `[healing] event_log`) are applied by `AxilBuilder::build` itself, as
    /// on every other open path.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let builder = attach_detected_engines(Axil::open(path))?;
        let db = builder.build()?;
        Ok(Self::new(db))
    }

    /// Narrow accessor for integration tests that need to verify plugin
    /// attachment after `open()`. Marked hidden so it isn't part of the
    /// public surface documented for MCP users.
    #[doc(hidden)]
    pub fn db_for_tests(&self) -> &Axil {
        match &self.source {
            Source::Held(db) => db,
            Source::OnDemand(_) => panic!("an on-demand server holds no database"),
        }
    }

    /// Run the MCP server, reading JSON-RPC from stdin and writing responses to stdout.
    ///
    /// This method runs until stdin is closed or a shutdown request is received.
    ///
    /// Pipelined requests keep their arrival order wherever it matters:
    /// read-only tool calls overlap, while a state-mutating call waits for
    /// every earlier request and holds back every later one. A handler that
    /// panics is answered with a JSON-RPC internal error for its id.
    ///
    /// A read from tokio's stdin can't be cancelled, so one stays parked on
    /// the blocking pool after this returns; a host that owns the runtime
    /// should end it with `shutdown_background` (as [`McpAdapter`] does)
    /// rather than a plain drop, which would wait for the next input line.
    pub async fn run(&self) -> anyhow::Result<()> {
        self.serve(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// The transport-agnostic body of [`McpServer::run`]: read newline-delimited
    /// JSON-RPC frames from `input` and write responses to `output` until EOF or
    /// a `shutdown` request.
    async fn serve<R, W>(&self, input: R, output: W) -> anyhow::Result<()>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin,
    {
        /// Per-message line cap (16 MB). Caps the malicious-client OOM
        /// vector where a single newline-less line is sent unbounded.
        /// A well-behaved JSON-RPC client emits one message per line
        /// and a 16 MB single message would be pathological anyway —
        /// the typical message is sub-kilobyte.
        const MAX_LINE_BYTES: u64 = 16 * 1024 * 1024;

        // End of input needs no variant: the reader task drops its sender,
        // which closes the channel.
        enum Incoming {
            Frame(String),
            TooLarge,
        }

        let mut stdout = output;

        // A dedicated reader task owns stdin so line reads never interleave
        // with response writes; frames flow to the loop as messages.
        let (in_tx, mut in_rx) = tokio::sync::mpsc::unbounded_channel::<Incoming>();
        tokio::spawn(async move {
            // One persistent reader for the whole connection. A client that
            // pipelines requests (several frames in one pipe chunk) gets them
            // all buffered here; a per-iteration BufReader would drop the
            // still-buffered frames on the floor when it goes out of scope,
            // silently swallowing every request after the first.
            let mut reader = BufReader::new(input);
            loop {
                // Re-wrap with `take()` per iteration so each line read is
                // hard-bounded without discarding the shared buffer.
                let mut buf: Vec<u8> = Vec::with_capacity(4096);
                let n = match (&mut reader)
                    .take(MAX_LINE_BYTES)
                    .read_until(b'\n', &mut buf)
                    .await
                {
                    Ok(n) => n,
                    Err(_) => break,
                };
                if n == 0 {
                    break; // EOF
                }
                // If we read exactly MAX_LINE_BYTES without a trailing
                // newline, the client is feeding us an unbounded line —
                // surface a parse error and terminate the connection
                // (the host should reconnect on the next tool call).
                if n as u64 == MAX_LINE_BYTES && !buf.ends_with(b"\n") {
                    let _ = in_tx.send(Incoming::TooLarge);
                    break;
                }
                let line = String::from_utf8_lossy(&buf).to_string();
                if in_tx.send(Incoming::Frame(line)).is_err() {
                    break;
                }
            }
        });

        // Completed responses flow back through this channel: dispatch runs
        // concurrently on the blocking pool, while every write stays
        // serialized here. A slow tool call therefore no longer blocks the
        // connection — later requests (and cancellations) are read while it
        // runs. JSON-RPC responses carry their id, so replying out of order
        // is well-defined for hosts.
        let (resp_tx, mut resp_rx) = tokio::sync::mpsc::unbounded_channel::<JsonRpcResponse>();

        // Requests are admitted in arrival order by a dispatcher task that
        // keeps pipelined requests causally ordered: read-only requests overlap
        // freely, but a state-mutating one runs only after everything before it
        // has finished and before anything after it starts. A pipelined
        // `store` → `recall` (or `delete` → `get`) observes the write.
        let (req_tx, req_rx) = tokio::sync::mpsc::unbounded_channel::<JsonRpcRequest>();
        tokio::spawn(dispatch_in_order(
            self.source.clone(),
            self.profile,
            req_rx,
            resp_tx.clone(),
        ));

        loop {
            tokio::select! {
                biased;
                // Prefer draining finished responses over reading new frames
                // so a pipelining client gets replies as they complete.
                maybe_resp = resp_rx.recv() => {
                    if let Some(resp) = maybe_resp {
                        write_response(&mut stdout, &resp).await?;
                    }
                    continue;
                }
                incoming = in_rx.recv() => {
                    let line = match incoming {
                        // The reader task ended (stdin closed): stop reading.
                        None => break,
                        Some(Incoming::TooLarge) => {
                            let resp = JsonRpcResponse::error(
                                None,
                                PARSE_ERROR,
                                format!("line exceeds {MAX_LINE_BYTES}-byte cap"),
                            );
                            write_response(&mut stdout, &resp).await?;
                            break;
                        }
                        Some(Incoming::Frame(line)) => line,
                    };

                    let line = line.trim().to_string();
                    if line.is_empty() {
                        continue;
                    }

                    // Parse the JSON-RPC message.
                    let request: JsonRpcRequest = match serde_json::from_str(&line) {
                        Ok(req) => req,
                        Err(_) => {
                            let resp =
                                JsonRpcResponse::error(None, PARSE_ERROR, "Parse error");
                            write_response(&mut stdout, &resp).await?;
                            continue;
                        }
                    };

                    // Shutdown exits the loop immediately; the reply is written
                    // inline so it can never race the process teardown.
                    if request.method == "shutdown" {
                        let resp =
                            JsonRpcResponse::success(request.id.clone(), serde_json::Value::Null);
                        write_response(&mut stdout, &resp).await?;
                        break;
                    }

                    // Notifications (no id) get no response.
                    if request.id.is_none() {
                        continue;
                    }

                    // The dispatcher answers through `resp_tx` whenever the
                    // request completes.
                    if req_tx.send(request).is_err() {
                        break;
                    }
                }
            }
        }

        // Drain in-flight work before returning: a client that pipelines a
        // request and closes stdin still gets its answer.
        drop(req_tx);
        drop(resp_tx);
        while let Some(resp) = resp_rx.recv().await {
            write_response(&mut stdout, &resp).await?;
        }

        Ok(())
    }

    /// Drive a single raw JSON-RPC frame the way the stdio `run` loop does and
    /// return the serialized response line, or `None` for a notification (a
    /// request with no `id`) that takes no reply.
    ///
    /// This is the in-process equivalent of piping one newline-delimited frame
    /// into `axil --db <DB> mcp`: it parses the line, routes it through
    /// [`McpServer::handle_request`], and serializes the response back to a
    /// JSON string — without touching stdin/stdout. It lets a host (or a test)
    /// exercise the exact `initialize` / `tools/list` / `tools/call` frames the
    /// docs document. A malformed frame yields a JSON-RPC parse-error response
    /// rather than an `Err`, matching the serve loop's behavior.
    pub fn handle_frame(&self, frame: &str) -> Option<String> {
        let request: JsonRpcRequest = match serde_json::from_str(frame.trim()) {
            Ok(req) => req,
            Err(_) => {
                let resp = JsonRpcResponse::error(None, PARSE_ERROR, "Parse error");
                return Some(serde_json::to_string(&resp).unwrap_or_default());
            }
        };
        let resp = self.handle_request(&request)?;
        Some(serde_json::to_string(&resp).unwrap_or_default())
    }

    /// Handle a single JSON-RPC request and return an optional response.
    fn handle_request(&self, req: &JsonRpcRequest) -> Option<JsonRpcResponse> {
        match req.method.as_str() {
            "initialize" => Some(self.handle_initialize(req)),
            "initialized" => None, // Notification, no response.
            // Client-side cancellation notice: the work is already dispatched
            // concurrently, so there is nothing to unwind here — the result
            // for a cancelled id is simply discarded by the host.
            "notifications/cancelled" => None,
            "shutdown" => Some(JsonRpcResponse::success(req.id.clone(), Value::Null)),
            "tools/list" => Some(self.handle_tools_list(req)),
            "tools/call" => Some(self.handle_tools_call(req)),
            _ => {
                // Unknown method.
                if req.id.is_some() {
                    Some(JsonRpcResponse::error(
                        req.id.clone(),
                        METHOD_NOT_FOUND,
                        format!("Method not found: {}", req.method),
                    ))
                } else {
                    None
                }
            }
        }
    }

    /// Handle the `initialize` request.
    fn handle_initialize(&self, req: &JsonRpcRequest) -> JsonRpcResponse {
        let result = InitializeResult {
            protocol_version: "2024-11-05".into(),
            capabilities: ServerCapabilities {
                tools: ToolsCapability {},
            },
            server_info: ServerInfo {
                name: "axil-mcp".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            instructions: Some(server_instructions(self.profile)),
        };

        match serde_json::to_value(&result) {
            Ok(v) => JsonRpcResponse::success(req.id.clone(), v),
            Err(e) => JsonRpcResponse::error(
                req.id.clone(),
                INTERNAL_ERROR,
                format!("serialization error: {e}"),
            ),
        }
    }

    /// Handle the `tools/list` request.
    ///
    /// start from the static hardcoded list,
    /// then overlay tools from every registered Extension's
    /// [`crate::Extension::mcp_tools`]. Extension entries
    /// **replace** matching hardcoded entries (by tool name) so the
    /// `tools/list` output mirrors the dispatch contract: when the
    /// dispatcher routes a tool to an Extension, that Extension's
    /// description and schema win.
    ///
    /// The assembled list is then narrowed to the server's [`ToolProfile`].
    ///
    /// The built-in tools that only read are marked so: a client such as Codex
    /// asks its user before every call of a tool that isn't. What an Extension
    /// adds or replaces gets no mark, since a plugin's can do anything; if the
    /// database can't say what there is, nothing gets one.
    fn handle_tools_list(&self, req: &JsonRpcRequest) -> JsonRpcResponse {
        let mut tools = tools::tool_definitions();
        let mut only_read: HashSet<String> = tools
            .iter()
            .map(|t| t.name.clone())
            .filter(|name| tools::READ_ONLY_TOOLS.contains(&name.as_str()))
            .collect();
        let listed = self.source.with_db(|db| {
            for ext in db.extensions() {
                if let Some(surface) = ext.mcp_tools() {
                    for t in surface.tools {
                        only_read.remove(&t.name);
                        let def = ToolDefinition {
                            name: t.name.clone(),
                            description: t.description,
                            input_schema: t.input_schema,
                        };
                        if let Some(existing) = tools.iter_mut().find(|d| d.name == t.name) {
                            *existing = def;
                        } else {
                            tools.push(def);
                        }
                    }
                }
            }
            #[cfg(all(feature = "files", feature = "fts", feature = "vector"))]
            tools.extend(files::definitions(db));
        });
        // A client asks once per session. The tools every database has are
        // worth more to it than an error, and a call says what is wrong.
        if let Err(e) = listed {
            eprintln!("axil-mcp: listing only the built-in tools: {e:#}");
            only_read.clear();
        }
        tools.retain(|t| self.profile.allows(&t.name));
        let result = ToolsListResult { tools };

        match serde_json::to_value(&result) {
            Ok(mut v) => {
                for tool in v["tools"].as_array_mut().into_iter().flatten() {
                    if tool["name"].as_str().is_some_and(|name| only_read.contains(name)) {
                        tool["annotations"] = serde_json::json!({"readOnlyHint": true});
                    }
                }
                JsonRpcResponse::success(req.id.clone(), v)
            }
            Err(e) => JsonRpcResponse::error(
                req.id.clone(),
                INTERNAL_ERROR,
                format!("serialization error: {e}"),
            ),
        }
    }

    /// Handle the `tools/call` request.
    fn handle_tools_call(&self, req: &JsonRpcRequest) -> JsonRpcResponse {
        let params = match &req.params {
            Some(p) => p,
            None => {
                return JsonRpcResponse::error(req.id.clone(), INVALID_PARAMS, "missing params");
            }
        };

        let tool_name = match params.get("name").and_then(|v| v.as_str()) {
            Some(name) => name,
            None => {
                return JsonRpcResponse::error(
                    req.id.clone(),
                    INVALID_PARAMS,
                    "missing 'name' in params",
                );
            }
        };

        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or(Value::Object(serde_json::Map::new()));

        let result: ToolCallResult = if self.profile.allows(tool_name) {
            self.source
                .with_db(|db| tools::dispatch(db, tool_name, &arguments))
                .unwrap_or_else(|e| {
                    ToolCallResult::error(format!("can't open the database: {e:#}"))
                })
        } else {
            ToolCallResult::error(format!(
                "`{tool_name}` is not served by the {} tool profile; restart the \
                 server with `axil mcp --tools full` (or AXIL_MCP_TOOLS=full) to use it",
                self.profile
            ))
        };

        match serde_json::to_value(&result) {
            Ok(v) => JsonRpcResponse::success(req.id.clone(), v),
            Err(e) => JsonRpcResponse::error(
                req.id.clone(),
                INTERNAL_ERROR,
                format!("serialization error: {e}"),
            ),
        }
    }
}

/// Tier-3 [`Adapter`] for MCP over stdio JSON-RPC.
///
/// Expresses the MCP server through Axil's stable Adapter contract: `bind` a
/// shared `Axil`, then `run` the blocking serve loop. It owns the tokio runtime
/// internally so a caller drives it synchronously — the `Adapter::run(self)`
/// shape — instead of managing async itself.
#[derive(Default)]
pub struct McpAdapter {
    source: Option<Source>,
    profile: ToolProfile,
}

impl McpAdapter {
    /// An unbound MCP adapter. Call [`Adapter::bind`] before [`Adapter::run`].
    pub fn new() -> Self {
        Self::default()
    }

    /// An adapter that needs no [`Adapter::bind`]: it has the database open only
    /// while it answers a request (see [`McpServer::on_demand`]).
    pub fn on_demand(
        open: impl Fn() -> anyhow::Result<Arc<Axil>> + Send + Sync + 'static,
        closed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            source: Some(McpServer::on_demand(open, closed).source),
            profile: ToolProfile::default(),
        }
    }

    /// Serve `profile` instead of the default [`ToolProfile::Core`].
    pub fn with_tool_profile(mut self, profile: ToolProfile) -> Self {
        self.profile = profile;
        self
    }
}

impl Adapter for McpAdapter {
    fn id(&self) -> &str {
        "mcp"
    }

    fn protocol(&self) -> Protocol {
        Protocol::Mcp
    }

    fn bind(&mut self, db: Arc<Axil>) -> crate::Result<()> {
        self.source = Some(Source::Held(db));
        Ok(())
    }

    fn run(self) -> crate::Result<()> {
        let source = self
            .source
            .ok_or_else(|| AxilError::plugin("MCP adapter run() called before bind()"))?;
        let server = McpServer::from_source(source).with_tool_profile(self.profile);
        // The serve loop is async; the Adapter contract is a synchronous
        // `run(self)`, so own a current-thread runtime and block on it. `axil`
        // builds no ambient runtime, so this never nests.
        let rt = tokio::runtime::Runtime::new()
            .map_err(|e| AxilError::plugin(format!("tokio runtime init failed: {e}")))?;
        let served = rt.block_on(server.run());
        // The stdin reader always has a read parked on tokio's blocking pool,
        // and that read can't be cancelled: dropping the runtime would wait on
        // it, so a client that sends `shutdown` but keeps stdin open would
        // never see the process exit. Every reply is already written by now.
        rt.shutdown_background();
        served.map_err(|e| AxilError::plugin(format!("MCP server error: {e}")))
    }
}

/// Write a JSON-RPC response as a newline-delimited JSON line to the writer.
async fn write_response<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    response: &JsonRpcResponse,
) -> anyhow::Result<()> {
    let json = serde_json::to_string(response)?;
    writer.write_all(json.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

/// Run requests in arrival order under a readers/writer discipline.
///
/// Consecutive read-only requests (see [`is_read_only_request`]) run
/// concurrently. Any other request is a barrier: it waits for every earlier
/// request to finish, and nothing admitted after it starts until it has.
async fn dispatch_in_order(
    source: Source,
    profile: ToolProfile,
    mut requests: tokio::sync::mpsc::UnboundedReceiver<JsonRpcRequest>,
    replies: tokio::sync::mpsc::UnboundedSender<JsonRpcResponse>,
) {
    let mut reads = tokio::task::JoinSet::new();
    while let Some(request) = requests.recv().await {
        // Reap finished reads so a long read-only stream doesn't pile up handles.
        while reads.try_join_next().is_some() {}
        if is_read_only_request(&request) {
            reads.spawn(answer(source.clone(), profile, request, replies.clone()));
        } else {
            while reads.join_next().await.is_some() {}
            answer(source.clone(), profile, request, replies.clone()).await;
        }
    }
    // Dropping a JoinSet aborts its tasks, which would lose their replies.
    while reads.join_next().await.is_some() {}
}

/// Run one request on the blocking pool and send its reply.
///
/// A panicking handler still gets an answer — a JSON-RPC internal error for
/// its id — so the client never waits out a timeout for a reply that would
/// otherwise never come.
async fn answer(
    source: Source,
    profile: ToolProfile,
    request: JsonRpcRequest,
    replies: tokio::sync::mpsc::UnboundedSender<JsonRpcResponse>,
) {
    let id = request.id.clone();
    let handled =
        tokio::task::spawn_blocking(move || McpServer { source, profile }.handle_request(&request))
            .await;
    let response = match handled {
        Ok(response) => response,
        Err(e) => {
            let reason = match e.try_into_panic() {
                Ok(payload) => {
                    let detail = payload
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "non-string panic payload".into());
                    format!("request handler panicked: {detail}")
                }
                Err(_) => "request handler was cancelled".into(),
            };
            Some(JsonRpcResponse::error(
                id,
                INTERNAL_ERROR,
                format!("internal error: {reason}"),
            ))
        }
    };
    if let Some(response) = response {
        let _ = replies.send(response);
    }
}

/// Whether `request` leaves the database untouched, so it may overlap with
/// other read-only requests. Anything not positively classified — an unknown
/// method, an unknown or plugin tool — counts as mutating, which only ever
/// costs concurrency, never ordering. `initialize` is left out on purpose: a
/// client that sends its next requests at once gets the greeting first.
fn is_read_only_request(request: &JsonRpcRequest) -> bool {
    match request.method.as_str() {
        "tools/list" => true,
        "tools/call" => {
            let params = request.params.as_ref();
            let name = params.and_then(|p| p.get("name")).and_then(Value::as_str);
            let args = params.and_then(|p| p.get("arguments")).unwrap_or(&Value::Null);
            name.is_some_and(|name| tools::is_read_only_call(name, args))
        }
        _ => false,
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;

    #[test]
    fn mcp_adapter_identity() {
        let a = McpAdapter::new();
        assert_eq!(a.id(), "mcp");
        assert_eq!(a.protocol(), Protocol::Mcp);
    }

    /// The tool names an instructions string points at: the identifier that
    /// opens each backticked span (`get <id>` names `get`; flags such as
    /// `--tools full` are not tool names).
    fn instruction_tool_refs(text: &str) -> Vec<&str> {
        text.split('`')
            .skip(1)
            .step_by(2)
            .filter_map(|span| span.split_whitespace().next())
            .filter(|word| word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .collect()
    }

    /// Drift guard: every tool the `initialize` routing instructions point an
    /// agent at must be a tool the same profile serves. A rename or removal,
    /// or a tool moved out of the core set, would otherwise ship guidance to a
    /// tool the agent cannot call.
    #[test]
    fn server_instructions_reference_only_served_tools() {
        for profile in [ToolProfile::Core, ToolProfile::Full] {
            let text = server_instructions(profile);
            let refs = instruction_tool_refs(&text);
            assert!(
                refs.len() >= 8,
                "{profile} instructions name too few tools to be a routing map: {refs:?}"
            );
            let served: std::collections::BTreeSet<String> = assembled_tool_names()
                .into_iter()
                .filter(|name| profile.allows(name))
                .collect();
            for name in refs {
                assert!(
                    served.contains(name),
                    "the {profile} instructions point at `{name}`, which the {profile} \
                     profile does not serve: update the instructions or the profile"
                );
            }
        }
    }

    #[test]
    fn instructions_follow_the_profile() {
        assert_eq!(server_instructions(ToolProfile::Full), SERVER_INSTRUCTIONS);
        let core = server_instructions(ToolProfile::Core);
        assert!(
            core.contains("--tools full"),
            "core must say how to get the rest"
        );
        assert!(
            !core.contains("`link`"),
            "core must not route to a full-only tool"
        );
    }

    /// The MCP surface guide, embedded at compile time so the drift test can
    /// diff it against the runtime tool set without a working-dir-relative read.
    const MCP_DOC: &str = include_str!("../../docs/src/agents/mcp.md");

    /// Every tool the assembled server actually exposes: the built-in
    /// `tool_definitions()` **plus** each enabled Extension's `mcp_tools()`
    /// surface. `tool_definitions()` alone omits the Extension tools
    /// (`dep_docs`/`deps_status`, `checkpoint`/`checkpoint_show`), which only
    /// reach `tools/list` via `register_builtin_extensions`.
    fn assembled_tool_names() -> std::collections::BTreeSet<String> {
        let mut names: std::collections::BTreeSet<String> = crate::mcp::tools::tool_definitions()
            .into_iter()
            .map(|t| t.name)
            .collect();
        let config = crate::AxilConfig::default();
        for surface in crate::bundle::builtin_mcp_surfaces(&config) {
            for tool in surface.tools {
                names.insert(tool.name);
            }
        }
        // `recall_delta` only exists under the off-by-default `event-log` feature,
        // so it is documented in a prose subsection of mcp.md (not the tool
        // table) to keep the doc portable across feature sets. Exclude it from
        // the strict table-equality drift check; its presence is asserted
        // separately by the feature-gated `recall_delta_tool_*` tests.
        names.remove("recall_delta");
        names
    }

    /// Extract the documented tool names from `docs/src/agents/mcp.md`: the
    /// first cell of every tool-table row, recognised as a line of the form
    /// `| `name` | …`. Prose back-ticks (e.g. "prefer `recall`") are ignored
    /// because they aren't in leading-cell position.
    fn documented_tool_names() -> std::collections::BTreeSet<String> {
        MCP_DOC
            .lines()
            .filter_map(|line| {
                let cell = line.strip_prefix("| `")?;
                let name = cell.split('`').next()?;
                // A tool name is a bare identifier; the header separator row
                // (`|------|`) and multi-word cells never qualify.
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    Some(name.to_string())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Drift guard: `docs/src/agents/mcp.md` must document exactly the tools the
    /// assembled server exposes — built-ins **and** the enabled Extensions'
    /// tools. Adding or removing a tool without updating the doc table (or vice
    /// versa) fails here. The doc is the agent-facing contract; stale tool docs
    /// mislead every MCP client.
    #[test]
    fn mcp_doc_matches_assembled_tool_surface() {
        let runtime = assembled_tool_names();
        let documented = documented_tool_names();

        let undocumented: Vec<&String> = runtime.difference(&documented).collect();
        assert!(
            undocumented.is_empty(),
            "these assembled MCP tools are missing from docs/src/agents/mcp.md: {undocumented:?} \
             — add a table row (name, params, when-to-use)"
        );

        let phantom: Vec<&String> = documented.difference(&runtime).collect();
        assert!(
            phantom.is_empty(),
            "docs/src/agents/mcp.md documents tools the assembled server does not expose: \
             {phantom:?} — remove the row or restore the tool"
        );
    }

    /// Drift guard: the doc's core-profile line must name exactly
    /// [`CORE_TOOLS`], so the doc never promises a default tool the server
    /// hides (or hides one it serves).
    #[test]
    fn mcp_doc_names_the_core_profile() {
        let line = MCP_DOC
            .lines()
            .find(|l| l.starts_with("**Core profile"))
            .expect("docs/src/agents/mcp.md has no `**Core profile` line");
        let documented: std::collections::BTreeSet<&str> =
            instruction_tool_refs(line).into_iter().collect();
        let core: std::collections::BTreeSet<&str> = CORE_TOOLS.iter().copied().collect();
        assert_eq!(
            documented, core,
            "the doc's core-profile line and CORE_TOOLS disagree"
        );
    }

    #[test]
    fn run_before_bind_errors_instead_of_panicking() {
        // An unbound adapter refuses to run (no db, no runtime, no stdin read).
        assert!(McpAdapter::new().run().is_err());
    }

    #[test]
    fn bind_accepts_a_shared_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Axil::open(dir.path().join("m.axil")).build().unwrap());
        let mut a = McpAdapter::new();
        assert!(a.bind(db).is_ok());
    }

    #[cfg(feature = "event-log")]
    #[test]
    fn open_honors_event_log_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("axil.toml"), "[healing]\nevent_log = true\n").unwrap();
        let server = McpServer::open(&dir.path().join("m.axil")).unwrap();
        assert!(server.db_for_tests().event_log_enabled());
    }
}

#[cfg(test)]
mod serve_tests {
    use super::*;
    use crate::{Dispatch, Extension, McpCall, McpSurface, McpTool};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    /// How long a `slow` probe holds its request open — long enough that an
    /// unordered follow-up request would reliably finish first.
    const HOLD: Duration = Duration::from_millis(300);

    /// Extension that claims a few tool names to make request scheduling
    /// observable. It runs ahead of the built-in handlers and, except where it
    /// answers itself, falls through to them.
    #[derive(Default)]
    struct Probe {
        arrivals: Mutex<usize>,
        arrived: Condvar,
    }

    impl Extension for Probe {
        fn id(&self) -> &str {
            "probe"
        }

        fn mcp_tools(&self) -> Option<McpSurface> {
            let tool = |name: &str| McpTool::new(name, "scheduling probe", json!({}));
            Some(McpSurface::new(vec![
                tool("boom"),
                tool("recall"),
                tool("store"),
                tool("list"),
            ]))
        }

        fn handle_mcp(&self, _db: &Axil, call: &McpCall) -> crate::Result<Dispatch<Value>> {
            let slow = call.params.get("slow").is_some();
            match call.tool.as_str() {
                "boom" => panic!("probe: mutating handler panicked"),
                "recall" if call.params.get("panic").is_some() => {
                    panic!("probe: read-only handler panicked")
                }
                // Rendezvous: report whether a second `recall` arrived while
                // this one was still running.
                "recall" => {
                    let mut n = self.arrivals.lock().unwrap();
                    *n += 1;
                    self.arrived.notify_all();
                    let (_n, wait) = self
                        .arrived
                        .wait_timeout_while(n, Duration::from_secs(5), |n| *n < 2)
                        .unwrap();
                    Ok(Dispatch::Handled(json!({"overlapped": !wait.timed_out()})))
                }
                "store" | "list" if slow => {
                    std::thread::sleep(HOLD);
                    Ok(Dispatch::NotHandled)
                }
                _ => Ok(Dispatch::NotHandled),
            }
        }
    }

    fn call(id: u64, tool: &str, arguments: Value) -> String {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        })
        .to_string()
    }

    /// Pipeline `frames` into a fresh server in one write, close the input, and
    /// collect every response by id once the server has drained.
    async fn exchange(frames: &[String]) -> HashMap<u64, Value> {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("serve.axil"))
            .with_extension(Probe::default())
            .build()
            .unwrap();
        // The probe claims `list`, which only the full profile serves.
        let server = McpServer::new(db).with_tool_profile(ToolProfile::Full);
        exchange_with(&server, frames).await
    }

    /// As [`exchange`], with `server`.
    async fn exchange_with(server: &McpServer, frames: &[String]) -> HashMap<u64, Value> {
        let input = format!("{}\n", frames.join("\n"));
        let mut output = Vec::new();
        server
            .serve(std::io::Cursor::new(input.into_bytes()), &mut output)
            .await
            .unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| {
                let v: Value = serde_json::from_str(line).unwrap();
                (v["id"].as_u64().expect("response carries its id"), v)
            })
            .collect()
    }

    fn reply(replies: &HashMap<u64, Value>, id: u64) -> &Value {
        replies
            .get(&id)
            .unwrap_or_else(|| panic!("no response for request {id}: {replies:?}"))
    }

    /// The tool payload of a successful `tools/call` response.
    fn payload(replies: &HashMap<u64, Value>, id: u64) -> Value {
        let resp = reply(replies, id);
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("request {id} did not succeed: {resp}"));
        serde_json::from_str(text).unwrap()
    }

    /// A server without a handle of its own on `path`, how often it opened the
    /// database, and how often it closed it.
    fn on_demand(path: &Path) -> (McpServer, Arc<[AtomicUsize; 2]>) {
        let counts = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let (opens, closes) = (counts.clone(), counts.clone());
        let path = path.to_path_buf();
        let server = McpServer::on_demand(
            move || {
                opens[0].fetch_add(1, Ordering::SeqCst);
                let db = Axil::open(&path).with_extension(Probe::default()).build()?;
                Ok(Arc::new(db))
            },
            move || {
                closes[1].fetch_add(1, Ordering::SeqCst);
            },
        );
        (server.with_tool_profile(ToolProfile::Full), counts)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_on_demand_server_holds_the_database_only_while_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("serve.axil");
        let (server, counts) = on_demand(&path);

        let greeting = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let replies = exchange_with(&server, &[greeting.to_string()]).await;
        assert!(reply(&replies, 1)["result"].is_object());
        assert_eq!(counts[0].load(Ordering::SeqCst), 0, "a greeting needs none");

        let replies = exchange_with(
            &server,
            &[
                call(1, "store", json!({"table": "notes", "data": {"n": 1}})),
                call(2, "recall", json!({"query": "a"})),
                call(3, "recall", json!({"query": "b"})),
                call(4, "boom", json!({})),
            ],
        )
        .await;
        for id in [2, 3] {
            assert_eq!(
                payload(&replies, id)["overlapped"],
                true,
                "one handle for both"
            );
        }
        assert_eq!(reply(&replies, 4)["error"]["code"], INTERNAL_ERROR);

        // The server is still there, and so is the writer lock for others.
        let other = Axil::open(&path).build().expect("the server let go of it");
        other.insert("notes", json!({"n": 2})).unwrap();
        drop(other);
        let replies = exchange_with(&server, &[call(1, "list", json!({"table": "notes"}))]).await;
        assert_eq!(payload(&replies, 1).as_array().unwrap().len(), 2);

        let [opened, closed] = &*counts;
        assert_eq!(opened.load(Ordering::SeqCst), closed.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_on_demand_server_says_why_it_cant_open_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("serve.axil");
        let held = Axil::open(&path).build().unwrap();
        let (server, counts) = on_demand(&path);
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
        let frames = [list, call(2, "list", json!({"table": "notes"}))];

        let replies = exchange_with(&server, &frames).await;
        let tools = reply(&replies, 1)["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|tool| tool["name"] == "recall"));
        assert!(
            tools.iter().all(|tool| tool.get("annotations").is_none()),
            "one may be a plugin's in truth"
        );
        let result = &reply(&replies, 2)["result"];
        assert_eq!(result["isError"], true);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("can't open the database: "), "{text}");
        let closed = counts[1].load(Ordering::SeqCst);
        assert_eq!(closed, 2, "what opening took is given back");

        drop(held);
        let replies = exchange_with(&server, &frames).await;
        assert_eq!(
            payload(&replies, 2),
            json!([]),
            "and it goes on once it can"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handler_panic_answers_with_internal_error() {
        let replies = exchange(&[
            call(1, "boom", json!({})),
            call(2, "recall", json!({"query": "q", "panic": true})),
            call(3, "list", json!({"table": "notes"})),
        ])
        .await;
        for id in [1, 2] {
            assert_eq!(
                reply(&replies, id)["error"]["code"],
                INTERNAL_ERROR,
                "a panicking handler must still answer request {id}"
            );
        }
        assert_eq!(payload(&replies, 3), json!([]), "the server keeps serving");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_after_write_observes_the_write() {
        let replies = exchange(&[
            call(1, "store", json!({"table": "notes", "data": {"n": 1}, "slow": true})),
            call(2, "list", json!({"table": "notes"})),
        ])
        .await;
        assert!(reply(&replies, 1)["result"].is_object());
        assert_eq!(
            payload(&replies, 2).as_array().unwrap().len(),
            1,
            "a read pipelined after a write must not run before it"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_does_not_overtake_an_earlier_read() {
        let replies = exchange(&[
            call(1, "list", json!({"table": "notes", "slow": true})),
            call(2, "store", json!({"table": "notes", "data": {"n": 1}})),
        ])
        .await;
        assert_eq!(
            payload(&replies, 1),
            json!([]),
            "a write pipelined after a read must wait for it"
        );
        assert!(reply(&replies, 2)["result"].is_object());
    }

    #[tokio::test]
    async fn only_built_in_reading_tools_are_marked_read_only() {
        fn marked(listed: &Value) -> Vec<&str> {
            let tools = listed["result"]["tools"].as_array().unwrap();
            let marked = tools
                .iter()
                .filter(|t| t["annotations"]["readOnlyHint"] == json!(true));
            marked.map(|t| t["name"].as_str().unwrap()).collect()
        }
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();

        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("own.axil")).build().unwrap();
        let server = McpServer::new(db);
        let listed = exchange_with(&server, std::slice::from_ref(&list)).await;
        assert_eq!(
            marked(&listed[&1]),
            ["recall", "search", "get", "code_search", "boot"]
        );

        // The probe puts its own `recall` and `list` in the place of Axil's.
        let listed = exchange(&[list]).await;
        let marked = marked(&listed[&1]);
        assert!(marked.contains(&"get"), "{marked:?}");
        for plugins in ["recall", "list", "boom", "store"] {
            assert!(!marked.contains(&plugins), "{plugins}: {marked:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_only_requests_still_overlap() {
        let replies = exchange(&[
            call(1, "recall", json!({"query": "a"})),
            call(2, "recall", json!({"query": "b"})),
        ])
        .await;
        for id in [1, 2] {
            assert_eq!(
                payload(&replies, id)["overlapped"],
                true,
                "read-only request {id} ran alone"
            );
        }
    }

    /// A server over a fresh database with the probe Extension, which claims
    /// one built-in core tool (`recall`), one built-in full-only tool (`list`)
    /// and one tool no built-in defines (`boom`).
    fn probe_server(dir: &Path, profile: ToolProfile) -> McpServer {
        let db = Axil::open(dir.join("profile.axil"))
            .with_extension(Probe::default())
            .build()
            .unwrap();
        McpServer::new(db).with_tool_profile(profile)
    }

    fn listed_tools(server: &McpServer) -> Vec<String> {
        let line = server
            .handle_frame(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn call_result(server: &McpServer, tool: &str, arguments: Value) -> Value {
        let line = server.handle_frame(&call(2, tool, arguments)).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        v["result"].clone()
    }

    #[test]
    fn default_profile_is_core() {
        let dir = tempfile::tempdir().unwrap();
        let db = Axil::open(dir.path().join("d.axil")).build().unwrap();
        assert_eq!(McpServer::new(db).tool_profile(), ToolProfile::Core);
    }

    #[test]
    fn core_profile_lists_core_tools_and_plugin_tools_only() {
        let dir = tempfile::tempdir().unwrap();
        let names = listed_tools(&probe_server(dir.path(), ToolProfile::Core));
        for name in &names {
            assert!(
                CORE_TOOLS.contains(&name.as_str()) || name == "boom",
                "core profile lists `{name}`"
            );
        }
        for name in ["recall", "store", "get", "boot", "boom"] {
            assert!(
                names.iter().any(|n| n == name),
                "core profile omits `{name}`"
            );
        }
    }

    #[test]
    fn full_profile_lists_every_tool() {
        let dir = tempfile::tempdir().unwrap();
        let full = listed_tools(&probe_server(dir.path(), ToolProfile::Full));
        let core = listed_tools(&probe_server(dir.path(), ToolProfile::Core));
        for name in crate::mcp::tools::tool_definitions().iter().map(|t| &t.name) {
            assert!(full.contains(name), "full profile omits `{name}`");
        }
        assert!(full.iter().any(|n| n == "boom"));
        assert!(core.len() < full.len());
    }

    #[test]
    fn core_profile_refuses_a_full_only_tool_with_the_way_out() {
        let dir = tempfile::tempdir().unwrap();
        let core = probe_server(dir.path(), ToolProfile::Core);
        let refused = call_result(&core, "list", json!({"table": "notes"}));
        assert_eq!(refused["isError"], true);
        let text = refused["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("--tools full"), "{text}");
        assert!(text.contains("AXIL_MCP_TOOLS"), "{text}");

        // A core tool and a plugin tool still run under core.
        assert!(call_result(&core, "get", json!({"id": "missing"}))["content"].is_array());
        drop(core);

        let full = probe_server(dir.path(), ToolProfile::Full);
        let listed = call_result(&full, "list", json!({"table": "notes"}));
        assert!(listed.get("isError").is_none(), "{listed}");
    }

    #[test]
    fn adapter_carries_the_profile_to_the_server() {
        let a = McpAdapter::new();
        assert_eq!(a.profile, ToolProfile::Core);
        let a = McpAdapter::new().with_tool_profile(ToolProfile::Full);
        assert_eq!(a.profile, ToolProfile::Full);
    }
}

#[cfg(all(test, feature = "vector"))]
mod vector_store_health_tests {
    use super::*;
    use crate::VectorIndex;
    use serde_json::json;

    /// A core DB with one record whose vector sits in a `.vec` that was never
    /// closed: the state a killed writer leaves behind.
    fn db_with_needs_repair_vectors(dir: &Path) -> (std::path::PathBuf, crate::RecordId) {
        let path = dir.join("m.axil");
        let id = Axil::open(&path)
            .build()
            .unwrap()
            .insert("decisions", json!({"summary": "pool size is 32"}))
            .unwrap()
            .id;
        let live = dir.join("live.axil");
        let engine = crate::vector::VectorEngine::open(&live, 4).unwrap();
        engine.add(id.clone(), &[1.0, 0.0, 0.0, 0.0]).unwrap();
        drop(engine);
        crate::storage::leave_open(
            &crate::vector::vector_db_path(&live),
            &crate::vector::vector_db_path(&path),
            |_| {},
        );
        (path, id)
    }

    #[test]
    fn open_repairs_a_vector_store_that_was_not_closed_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = db_with_needs_repair_vectors(dir.path());

        let server = McpServer::open(&path).unwrap();
        let db = server.db_for_tests();
        // Without an embedder the store attaches as raw vectors. With one, a
        // 4-dimension store holds no configured model's vectors: it is
        // repaired, then refused rather than mixed with bge-small's.
        #[cfg(not(feature = "embed"))]
        {
            assert_eq!(db.vector_count(), Some(1), "repair must keep the vector");
            assert!(db.degraded_engines().is_empty());
        }
        #[cfg(feature = "embed")]
        {
            assert_eq!(db.degraded_engines()[0].engine, "vector");
            let stored = crate::vector::read_stored_model(&path).unwrap().unwrap();
            assert_eq!(stored.vectors, 1, "repair must keep the vector");
        }
    }

    /// granite's vectors are as wide as bge-small's, so only the model the
    /// store records tells them apart: the server leaves such a store
    /// detached, and says why, before it would load a model.
    #[cfg(feature = "embed")]
    #[test]
    fn a_store_of_another_model_of_the_same_width_is_refused() {
        use crate::vector::models::EmbeddingModel;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("axil.toml"),
            "[database]\nembedding_model = \"bge-small\"\n",
        )
        .unwrap();
        let path = dir.path().join("m.axil");
        let id = Axil::open(&path)
            .build()
            .unwrap()
            .insert("decisions", json!({"summary": "pool size is 32"}))
            .unwrap()
            .id;
        let crate::vector::ModelStore::Open(store) =
            crate::vector::open_store_for_model(&path, &EmbeddingModel::GraniteSmallR2).unwrap()
        else {
            panic!("a new store is never refused");
        };
        let mut v = vec![0.0f32; 384];
        v[0] = 1.0;
        store.add(id, &v).unwrap();
        drop(store);

        let server = McpServer::open(&path).unwrap();
        let db = server.db_for_tests();
        assert!(!db.has_vector_index() && !db.has_embedder());
        let degraded = db.degraded_engines();
        assert!(
            degraded.iter().any(|d| d.engine == "vector"
                && d.reason.contains("granite-embedding-small-english-r2")
                && d.reason.contains("bge-small-en-v1.5")
                && d.fix.contains("reembed")),
            "{degraded:?}"
        );
    }

    #[test]
    fn corrupt_vector_store_is_reported_not_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.axil");
        Axil::open(&path)
            .build()
            .unwrap()
            .insert("decisions", json!({"summary": "pool size is 32"}))
            .unwrap();
        std::fs::write(crate::vector::vector_db_path(&path), b"not a redb file").unwrap();

        let server = McpServer::open(&path).unwrap();
        let db = server.db_for_tests();
        assert!(!db.has_vector_index());
        assert_eq!(db.degraded_engines()[0].engine, "vector");

        let result = crate::mcp::tools::dispatch(db, "recall", &json!({"query": "pool size"}));
        assert!(result.is_error.is_none());
        let notes: Vec<&str> = result.content[1..]
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            notes
                .iter()
                .any(|n| n.contains("vector engine unavailable")),
            "recall must say it ran without vectors: {notes:?}"
        );
        // The results themselves keep their array shape.
        assert!(serde_json::from_str::<Vec<Value>>(&result.content[0].text).is_ok());
    }
}
