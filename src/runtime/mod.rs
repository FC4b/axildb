//! WASM runtime for loading sandboxed Extension components against the
//! `axil:plugin` WIT world (see `wit/axil-plugin.wit`).
//!
//! Behind the `wasm-host` Cargo feature: **default builds carry zero Wasmtime
//! dependency**, preserving Axil's small-binary posture. It embeds the engine,
//! enables the Component Model and a deny-by-default resource posture (fuel +
//! epoch interruption, no ambient WASI), and compiles/validates `.wasm`
//! **components**. The host-ABI implementation and the `WasmExtension` shim
//! build directly on `WasmHost`.

/// Generated host + guest bindings for the `axil:plugin@1.0.0` world, produced
/// from `wit/axil-plugin.wit` at compile time. The host-side imports trait this
/// generates is what the host implements against a live `Axil`; the guest
/// proxy is what the `WasmExtension` shim calls across the boundary.
///
/// Generating these here is also the strongest validation of the WIT: it must
/// be not just syntactically valid (`wasm-tools`) but codegen-compatible.
#[cfg(feature = "wasm-host")]
#[allow(dead_code, clippy::all)] // generated; consumed by the host ABI + shim
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "plugin",
    });
}

#[cfg(feature = "wasm-host")]
mod host {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use anyhow::Result;
    use sha2::{Digest, Sha256};
    use wasmtime::component::{Component, Linker};
    use wasmtime::{Config, Engine, Store};

    /// Default per-instance CPU budget (Wasmtime fuel units). Generous for a
    /// well-behaved plugin; a runaway guest exhausts it and traps.
    const DEFAULT_FUEL: u64 = 10_000_000_000;

    /// How often the background ticker advances the engine epoch. The wall-clock
    /// timeout is enforced in multiples of this, so it bounds the worst-case
    /// overrun (a guest can run at most one extra tick past its deadline).
    const EPOCH_TICK: Duration = Duration::from_millis(10);

    /// Default per-call wall-clock budget. Generous — a well-behaved handler
    /// returns in microseconds; this only bounds a *runaway* guest (one CPU
    /// metering alone wouldn't stop fast enough, or one wedged in a host call).
    const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

    /// Bytes of source-content SHA-256 prepended to a cached `.cwasm` artifact.
    /// The artifact is `[32-byte source hash][wasmtime-serialized component]`, so
    /// a content change self-invalidates the cache without a separate manifest.
    const CACHE_TAG_LEN: usize = 32;

    /// The `axil:plugin` ABI version this host *implements* — the version of the
    /// WIT world `bindgen!` is generated from (`wit/axil-plugin.wit`). A loaded
    /// guest declares its own (in its exported `axil:plugin/extension@X.Y.Z`
    /// interface); [`WasmHost::check_abi`] reconciles the two.
    pub const HOST_ABI_MAJOR: u64 = 1;
    /// Minor component of [`HOST_ABI_MAJOR`] — additive features within a major.
    pub const HOST_ABI_MINOR: u64 = 0;

    /// Major ABI versions this host can load. A breaking change bumps the major;
    /// the host stays compatible with the previous major (the "N and N-1" promise
    /// in `wit/axil-plugin.wit`) by bundling its bindings. Today only major 1
    /// exists, so this is `[1]`; a future host that ships a `@2.0.0` world adds
    /// `2` here and keeps `1`.
    pub const SUPPORTED_ABI_MAJORS: &[u64] = &[HOST_ABI_MAJOR];

    /// The `axil:plugin@X.Y.Z` ABI version a component is built against, parsed
    /// from its exported `axil:plugin/extension@…` interface name.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AbiVersion {
        pub major: u64,
        pub minor: u64,
        pub patch: u64,
    }

    impl AbiVersion {
        /// Parse from a component export name like
        /// `axil:plugin/extension@1.0.0`. Returns `None` for any other interface.
        pub(crate) fn from_export_name(name: &str) -> Option<Self> {
            Self::parse(name.strip_prefix("axil:plugin/extension@")?)
        }

        /// Parse a bare `major[.minor[.patch]]` — only the major is required, so
        /// a major-only `@1` parses as `1.0.0` (and is then version-checked)
        /// rather than being misreported as "not an Axil plugin". A
        /// pre-release/build suffix on a component is ignored.
        fn parse(v: &str) -> Option<Self> {
            let digits = |s: &str| -> u64 {
                s.split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(0)
            };
            let mut it = v.split('.');
            let major = it.next()?.parse().ok()?;
            let minor = it.next().map(digits).unwrap_or(0);
            let patch = it.next().map(digits).unwrap_or(0);
            Some(Self {
                major,
                minor,
                patch,
            })
        }
    }

    impl std::fmt::Display for AbiVersion {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
        }
    }

    /// Owns the background thread that advances the engine epoch. Shared via
    /// `Arc` so the ticker lives as long as the `WasmHost` **or any loaded
    /// `WasmExtension`** — extensions are registered into a long-lived `Axil`
    /// and outlive the host that loaded them, and the wall-clock timeout only
    /// works while the epoch keeps advancing. Dropped (thread stopped + joined)
    /// when the last holder goes.
    pub(crate) struct EpochTicker {
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl Drop for EpochTicker {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// The WASM host runtime: owns a configured Wasmtime [`Engine`] shared by
    /// every loaded plugin, plus the background **epoch ticker** that backs the
    /// wall-clock timeout.
    pub struct WasmHost {
        engine: Engine,
        /// Per-call wall-clock budget, expressed in epoch ticks (see
        /// [`EPOCH_TICK`]). The shim resets each guest call's deadline to this.
        deadline_ticks: u64,
        /// The epoch ticker, shared with every loaded plugin so it survives the
        /// host's drop (the plugins outlive it).
        epoch: Arc<EpochTicker>,
    }

    impl WasmHost {
        /// Build a host with the Component Model enabled and the sandbox
        /// primitives a misbehaving guest is bounded with: CPU via fuel metering
        /// and wall-clock via epoch interruption. The WASI ctx is empty, so no
        /// ambient filesystem/network/env/stdio is granted (clocks/random stay
        /// available so std guests run — see [`PluginState`]).
        ///
        /// Spawns a background thread that advances the engine epoch every
        /// [`EPOCH_TICK`]; combined with the per-call deadline the shim sets, a
        /// guest that runs longer than the timeout traps instead of hanging the
        /// host. The thread is stopped and joined when the `WasmHost` is dropped.
        pub fn new() -> Result<Self> {
            let mut config = Config::new();
            config.wasm_component_model(true);
            config.consume_fuel(true);
            config.epoch_interruption(true);
            let engine = Engine::new(&config)?;

            // Ticker: advance the epoch on a fixed cadence so epoch-based
            // deadlines actually fire. The thread owns a cheap Engine clone
            // (Arc-backed) and exits within one tick of `stop` being set.
            let stop = Arc::new(AtomicBool::new(false));
            let handle = {
                let engine = engine.clone();
                let stop = Arc::clone(&stop);
                std::thread::Builder::new()
                    .name("axil-wasm-epoch".into())
                    .spawn(move || {
                        while !stop.load(Ordering::Relaxed) {
                            std::thread::sleep(EPOCH_TICK);
                            engine.increment_epoch();
                        }
                    })
                    .ok()
            };

            Ok(Self {
                engine,
                deadline_ticks: ticks_for(DEFAULT_CALL_TIMEOUT),
                epoch: Arc::new(EpochTicker { stop, handle }),
            })
        }

        /// A handle that keeps the epoch ticker alive. A loaded plugin holds one
        /// so the wall-clock timeout keeps advancing after the `WasmHost` that
        /// loaded it is dropped (the extension outlives the host).
        pub(crate) fn epoch_handle(&self) -> Arc<EpochTicker> {
            Arc::clone(&self.epoch)
        }

        /// Per-call CPU budget (Wasmtime fuel units). The shim refills this
        /// before every guest call so fuel is per-call, not a cumulative budget
        /// that eventually bricks a long-lived plugin.
        pub fn fuel_budget(&self) -> u64 {
            DEFAULT_FUEL
        }

        /// Override the per-call wall-clock timeout (default 30s). Applies to
        /// plugins loaded *after* this call (the shim captures the budget at
        /// load). Mainly for tests and for hosts that want a tighter bound.
        pub fn with_call_timeout(mut self, timeout: Duration) -> Self {
            self.deadline_ticks = ticks_for(timeout);
            self
        }

        /// Per-call wall-clock budget in epoch ticks — what the shim sets as each
        /// guest call's epoch deadline.
        pub fn deadline_ticks(&self) -> u64 {
            self.deadline_ticks
        }

        /// The underlying engine (shared across loaded plugins).
        pub fn engine(&self) -> &Engine {
            &self.engine
        }

        /// Compile + validate a `.wasm` **component** from bytes — the first
        /// gate of the load path. A core module (not a component)
        /// or malformed bytes are rejected here, before any instantiation.
        pub fn load_component(&self, bytes: &[u8]) -> Result<Component> {
            Component::new(&self.engine, bytes)
        }

        /// Like [`load_component`](Self::load_component), but backed by an
        /// on-disk **compiled-module cache** at `cache_file`.
        ///
        /// Every `axil <plugin-cmd>` is a fresh process that reloads the plugin
        /// set; without a cache each invocation Cranelift-compiles every
        /// installed component from scratch — a real, repeated, user-visible
        /// cost. The cache stores `[32-byte source SHA-256][serialized
        /// component]`; a hit deserializes the precompiled artifact (no
        /// Cranelift), a content change or version drift falls back to a
        /// recompile that rewrites the file. There is exactly one cache file per
        /// plugin, so an in-place upgrade overwrites rather than accumulates.
        ///
        /// Caching is best-effort: a read/write/deserialize failure only costs a
        /// recompile, never correctness.
        ///
        /// # Safety
        /// [`Component::deserialize`] is `unsafe` because a precompiled artifact
        /// is essentially native code. This is sound here because the artifact is
        /// (a) produced by *this* process from the exact source bytes, (b) stored
        /// in a directory the host owns, (c) gated on a SHA-256 of the current
        /// source so a mismatched file is never deserialized, and (d) further
        /// validated by Wasmtime's own embedded version/config tag (a drift
        /// returns `Err`, not UB). An attacker who can write the cache dir can
        /// already replace the `.wasm` itself, so the cache widens no trust
        /// boundary.
        pub fn load_component_cached(&self, bytes: &[u8], cache_file: &Path) -> Result<Component> {
            let want = Sha256::digest(bytes);
            if let Ok(cached) = std::fs::read(cache_file) {
                if cached.len() > CACHE_TAG_LEN && cached[..CACHE_TAG_LEN] == want[..] {
                    // SAFETY: see method docs — self-produced, content-keyed
                    // artifact; Wasmtime validates its own version tag and errors
                    // (not UB) on drift, so a stale hit recompiles below.
                    if let Ok(c) =
                        unsafe { Component::deserialize(&self.engine, &cached[CACHE_TAG_LEN..]) }
                    {
                        return Ok(c);
                    }
                }
            }
            let component = Component::new(&self.engine, bytes)?;
            if let Ok(serialized) = component.serialize() {
                let mut buf = Vec::with_capacity(CACHE_TAG_LEN + serialized.len());
                buf.extend_from_slice(&want);
                buf.extend_from_slice(&serialized);
                let _ = atomic_write(cache_file, &buf);
            }
            Ok(component)
        }

        /// The `axil:plugin` ABI version a loaded `component` is built against,
        /// read from its exported `axil:plugin/extension@…` interface. `None` if
        /// the component exports no such interface (i.e. it isn't an Axil plugin).
        pub fn detected_abi(&self, component: &Component) -> Option<AbiVersion> {
            component
                .component_type()
                .exports(&self.engine)
                .find_map(|(name, _)| AbiVersion::from_export_name(name))
        }

        /// Reconcile a component's declared `axil:plugin` ABI against what this
        /// host implements, returning the detected version on success.
        ///
        /// This is the load-time **version-negotiation** gate: it
        /// turns the otherwise-cryptic Wasmtime link failure ("expected export
        /// `axil:plugin/extension@1.0.0`…") that an incompatible world produces
        /// at instantiation into a precise, actionable error *before* any
        /// instantiation. The accepted range is the "N and N-1" promise in the
        /// WIT: a supported major, and — within the host's own major — a minor no
        /// newer than the host implements (a newer minor may use host imports
        /// this build doesn't provide).
        pub fn check_abi(&self, component: &Component) -> Result<AbiVersion> {
            let Some(v) = self.detected_abi(component) else {
                anyhow::bail!(
                    "not an Axil plugin: the component exports no \
                     `axil:plugin/extension` interface — build it against the \
                     axil:plugin@{HOST_ABI_MAJOR}.{HOST_ABI_MINOR} WIT (wit/axil-plugin.wit)"
                );
            };
            if !SUPPORTED_ABI_MAJORS.contains(&v.major) {
                anyhow::bail!(
                    "plugin ABI mismatch: built against axil:plugin@{v} (major {}), \
                     but this axil supports major version(s) {:?}. Rebuild the \
                     plugin against this host's WIT, or upgrade axil.",
                    v.major,
                    SUPPORTED_ABI_MAJORS
                );
            }
            if v.major == HOST_ABI_MAJOR && v.minor > HOST_ABI_MINOR {
                anyhow::bail!(
                    "plugin ABI too new: built against axil:plugin@{v}, but this \
                     axil implements axil:plugin@{HOST_ABI_MAJOR}.{HOST_ABI_MINOR}. \
                     The plugin may use host imports this build doesn't provide — \
                     upgrade axil."
                );
            }
            Ok(v)
        }

        /// Instantiate a loaded component, wiring the `axil:plugin` host imports
        /// against `state`. The returned `Store` + `Plugin` bindings
        /// are what the `WasmExtension` shim drives to call the guest's exports.
        ///
        /// `add_to_linker` registers every host import (record CRUD, recall,
        /// graph, fts, embed, config, log) so the guest's calls back into Axil
        /// resolve to the [`PluginState`](crate::runtime::PluginState) host impl.
        pub fn instantiate(
            &self,
            component: &Component,
            state: crate::runtime::abi::PluginState,
        ) -> Result<(Store<crate::runtime::abi::PluginState>, crate::runtime::bindings::Plugin)> {
            let mut store = Store::new(&self.engine, state);
            // Seed the CPU budget so the guest can run; a CPU-bound plugin
            // exhausts it and traps rather than hanging the host. The shim
            // refills it per call (see `WasmExtension::begin_call`) so it isn't a
            // cumulative budget that eventually bricks a long-lived plugin.
            store.set_fuel(DEFAULT_FUEL)?;
            // Wall-clock bound: the host's ticker advances the epoch every
            // `EPOCH_TICK`, and the shim resets this deadline before each guest
            // call (so the budget is per-call, not cumulative). A guest that runs
            // past it traps instead of hanging the host.
            store.set_epoch_deadline(self.deadline_ticks);
            let linker = self.host_linker()?;
            let plugin = crate::runtime::bindings::Plugin::instantiate(&mut store, component, &linker)?;
            Ok((store, plugin))
        }

        /// Build a [`Linker`] with every `axil:plugin` host import registered.
        /// Exposed so the host-import wiring can be verified without a guest
        /// component (a guest is required for full instantiation, since that
        /// also binds the guest's exports).
        pub fn host_linker(&self) -> Result<Linker<crate::runtime::abi::PluginState>> {
            let mut linker = Linker::<crate::runtime::abi::PluginState>::new(&self.engine);
            // WASI (deny-by-default ctx) so std-using guests instantiate.
            wasmtime_wasi::add_to_linker_sync(&mut linker)?;
            crate::runtime::bindings::Plugin::add_to_linker(&mut linker, |s| s)?;
            Ok(linker)
        }
    }

    /// Convert a wall-clock timeout into a count of [`EPOCH_TICK`]s, rounded up,
    /// and clamped to ≥1 so a tiny timeout still admits at least one tick.
    fn ticks_for(timeout: Duration) -> u64 {
        let tick = EPOCH_TICK.as_nanos().max(1);
        let ticks = timeout.as_nanos().div_ceil(tick);
        (ticks as u64).max(1)
    }

    /// Write `data` to `path` atomically: create the parent dir, write a temp
    /// sibling unique per (process, call), then rename onto `path` (atomic on
    /// POSIX). No reader ever observes a half-written cache file, and two
    /// concurrent loads in the *same* process can't race on the same temp path
    /// (the PID alone isn't unique within a process). Atomic rename also means a
    /// self-produced artifact is never left truncated for the deserialize path.
    fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&tmp, data)?;
        // POSIX rename atomically replaces an existing dest; Windows rename
        // errors if the dest already exists, so remove it first there. A failed
        // cache write is non-fatal — the loader falls back to recompiling.
        #[cfg(windows)]
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)
    }
}

#[cfg(feature = "wasm-host")]
pub use host::{
    AbiVersion, WasmHost, HOST_ABI_MAJOR, HOST_ABI_MINOR, SUPPORTED_ABI_MAJORS,
};

#[cfg(feature = "wasm-host")]
pub(crate) use host::EpochTicker;

#[cfg(feature = "wasm-host")]
pub use abi::{Capabilities, PluginState};

#[cfg(feature = "wasm-host")]
pub use shim::WasmExtension;

/// Makes a loaded `.wasm` component "just another `dyn Extension`":
/// [`WasmExtension`] implements [`crate::Extension`] by calling the guest's
/// exports across the sandbox boundary, so a loaded plugin registers into
/// `db.extensions()` and flows through dispatch / dynamic CLI / boot exactly
/// like a native Extension — with zero per-plugin host code.
#[cfg(feature = "wasm-host")]
mod shim {
    use std::sync::{Arc, Mutex, MutexGuard};

    use crate::{
        AxilError, CliArg, CliInvocation, CliOutput, CliSubcommand, CliSurface, Dispatch, Extension,
        Hit, McpCall, McpSurface, McpTool, RefreshOpts, RefreshReport,
    };
    use wasmtime::component::Component;
    use wasmtime::Store;

    use crate::runtime::bindings::axil::plugin::types as wit;
    use crate::runtime::bindings::Plugin;
    use crate::runtime::{AbiVersion, EpochTicker, PluginState, WasmHost};

    /// The instantiated guest + its store. Wasmtime's `Store` is `!Sync`, so the
    /// `WasmExtension` wraps this in a `Mutex` to satisfy `Extension: Send + Sync`
    /// calls into the guest serialize on the instance lock.
    struct Instance {
        store: Store<PluginState>,
        plugin: Plugin,
        /// Set once a guest call traps (epoch timeout / fuel exhaustion / panic).
        /// A trapped Wasmtime instance is non-reentrant, so every later call must
        /// be refused with a clear error rather than reused and failing opaquely.
        poisoned: bool,
    }

    /// A loaded WASM plugin presented as a native [`Extension`].
    ///
    /// Metadata is fetched once at load and cached so the
    /// borrow-returning trait methods never cross the boundary; handlers call
    /// the guest on demand under the instance lock.
    pub struct WasmExtension {
        inner: Mutex<Instance>,
        id: String,
        display_name: String,
        // Leaked at load so `table_prefixes(&self) -> &[&str]` can serve from
        // cache. A plugin lives for the process, so this is a bounded one-time leak.
        prefixes: Vec<&'static str>,
        cli: Option<CliSurface>,
        mcp: Option<McpSurface>,
        abi: AbiVersion,
        /// Per-call wall-clock budget (epoch ticks), reset on the store before
        /// every guest call so a runaway handler traps instead of hanging.
        deadline_ticks: u64,
        /// Per-call CPU budget (fuel units), refilled before every guest call so
        /// fuel is per-call, not a cumulative budget that bricks the plugin.
        fuel: u64,
        /// Keeps the host's epoch ticker alive for as long as this plugin lives —
        /// without it the wall-clock timeout freezes once the loading `WasmHost`
        /// is dropped (the extension outlives it).
        _epoch: Arc<EpochTicker>,
    }

    impl WasmExtension {
        /// Instantiate `component` against the host imports and cache its
        /// metadata — the load gate (a guest that traps here is rejected, not
        /// surfaced as a runtime error).
        pub fn load(
            host: &WasmHost,
            component: &Component,
            state: PluginState,
        ) -> anyhow::Result<Self> {
            // Version-negotiation gate: a clean, actionable error for an
            // incompatible ABI, before the cryptic Wasmtime link failure that
            // instantiation would otherwise surface.
            let abi = host.check_abi(component)?;
            let (mut store, plugin) = host.instantiate(component, state)?;
            let ext = plugin.axil_plugin_extension();
            let id = ext.call_id(&mut store)?;
            let display_name = ext.call_display_name(&mut store)?;
            let declared = ext.call_table_prefixes(&mut store)?;
            // The table-prefix jail is only as strong as the prefixes the guest
            // declares, so validate them: empty or bare `_` would make
            // `check_prefix`'s `starts_with` match every (or every internal)
            // table, defeating the sandbox. Require each to be a specific
            // `_`-namespaced prefix — a plugin owns prefixed tables, never the
            // core user tables (`decisions`, `errors`, …).
            for p in &declared {
                if p.len() < 2 || !p.starts_with('_') {
                    anyhow::bail!(
                        "plugin `{id}` declares an invalid table prefix {p:?}: a prefix \
                         must start with `_` and be more specific than `_` (it jails the \
                         plugin's writes; an empty or `_`-only prefix would let it write \
                         every table)"
                    );
                }
            }
            // Constrain the plugin's host writes to exactly the tables it
            // declares it owns (the host ABI's prefix check reads these).
            store.data_mut().set_prefixes(declared.clone());
            let prefixes: Vec<&'static str> = declared
                .into_iter()
                .map(|s| &*Box::leak(s.into_boxed_str()))
                .collect();
            let cli = ext.call_cli_commands(&mut store)?.map(cli_surface_from_wit);
            let mcp = ext.call_mcp_tools(&mut store)?.map(mcp_surface_from_wit);
            Ok(Self {
                inner: Mutex::new(Instance {
                    store,
                    plugin,
                    poisoned: false,
                }),
                id,
                display_name,
                prefixes,
                cli,
                mcp,
                abi,
                deadline_ticks: host.deadline_ticks(),
                fuel: host.fuel_budget(),
                _epoch: host.epoch_handle(),
            })
        }

        /// The `axil:plugin` ABI version this plugin was built against (for
        /// `axil ext list`/`info` diagnostics).
        pub fn abi(&self) -> AbiVersion {
            self.abi
        }

        fn lock(&self) -> Result<MutexGuard<'_, Instance>, AxilError> {
            self.inner
                .lock()
                .map_err(|_| AxilError::plugin("plugin instance lock poisoned"))
        }

        /// Lock the instance, refuse a poisoned (post-trap) one, and arm fresh
        /// per-call CPU + wall-clock budgets. Every guest call goes through here
        /// so both budgets are per-call, not cumulative — a slow call doesn't
        /// starve the next one, and fuel can't monotonically deplete.
        fn begin_call(&self) -> Result<MutexGuard<'_, Instance>, AxilError> {
            let mut guard = self.lock()?;
            if guard.poisoned {
                return Err(AxilError::plugin(format!(
                    "plugin `{}` is disabled: a previous call trapped (timeout, fuel \
                     exhaustion, or panic) and the instance is non-reentrant — \
                     reinstall the plugin or restart the process to recover",
                    self.id
                )));
            }
            guard
                .store
                .set_fuel(self.fuel)
                .map_err(|e| AxilError::plugin(format!("failed to refill plugin fuel: {e}")))?;
            guard.store.set_epoch_deadline(self.deadline_ticks);
            Ok(guard)
        }

        /// Drive one guest call under the instance lock with per-call budgets.
        /// `f` runs the actual export against the store; a Wasmtime trap (Err)
        /// poisons the instance so later calls fail cleanly instead of reusing a
        /// dead store. Returns the guest's own (flattened) return value.
        fn call_guest<T>(
            &self,
            f: impl FnOnce(&mut Store<PluginState>, &Plugin) -> wasmtime::Result<T>,
        ) -> Result<T, AxilError> {
            let mut inner = self.begin_call()?;
            let result = {
                let Instance { store, plugin, .. } = &mut *inner;
                f(store, plugin)
            };
            match result {
                Ok(t) => Ok(t),
                Err(e) => {
                    inner.poisoned = true;
                    Err(trap_err(e))
                }
            }
        }
    }

    impl Extension for WasmExtension {
        fn id(&self) -> &str {
            &self.id
        }
        fn display_name(&self) -> &str {
            &self.display_name
        }
        fn table_prefixes(&self) -> &[&str] {
            &self.prefixes
        }
        fn cli_commands(&self) -> Option<CliSurface> {
            self.cli.clone()
        }
        fn mcp_tools(&self) -> Option<McpSurface> {
            self.mcp.clone()
        }

        fn boot_block(&self, _db: &crate::Axil) -> Option<String> {
            // Infallible in the trait, but a guest error/trap is logged (not
            // silently swallowed) so an operator can see why a plugin's block is
            // missing — and `call_guest` poisons the instance on a trap.
            match self.call_guest(|store, plugin| {
                plugin.axil_plugin_extension().call_boot_block(&mut *store)
            }) {
                Ok(Ok(block)) => block,
                Ok(Err(e)) => {
                    crate::diagln!("[plugin {}] boot_block error: {e:?}", self.id);
                    None
                }
                Err(e) => {
                    crate::diagln!("[plugin {}] boot_block failed: {e}", self.id);
                    None
                }
            }
        }

        fn handle_cli(
            &self,
            _db: &crate::Axil,
            invocation: &CliInvocation,
        ) -> Result<Dispatch<CliOutput>, AxilError> {
            let wit_inv = wit::CliInvocation {
                command_path: invocation.command_path.clone(),
                args: invocation.args.clone(),
                stdin: invocation.stdin.clone(),
            };
            let res = self.call_guest(|store, plugin| {
                plugin
                    .axil_plugin_extension()
                    .call_handle_cli(&mut *store, &wit_inv)
            })?;
            match res {
                Ok(wit::DispatchCli::Handled(out)) => Ok(Dispatch::Handled(CliOutput {
                    exit_code: out.exit_code,
                    stdout: out.stdout,
                    stderr: out.stderr,
                })),
                Ok(wit::DispatchCli::NotHandled) => Ok(Dispatch::NotHandled),
                Err(e) => Err(plugin_err(e)),
            }
        }

        fn handle_mcp(
            &self,
            _db: &crate::Axil,
            call: &McpCall,
        ) -> Result<Dispatch<serde_json::Value>, AxilError> {
            let wit_call = wit::McpCall {
                tool: call.tool.clone(),
                params: serde_json::to_string(&call.params).unwrap_or_else(|_| "null".into()),
            };
            let res = self.call_guest(|store, plugin| {
                plugin
                    .axil_plugin_extension()
                    .call_handle_mcp(&mut *store, &wit_call)
            })?;
            match res {
                Ok(wit::DispatchMcp::Handled(json)) => {
                    let v = serde_json::from_str(&json)
                        .map_err(|e| AxilError::plugin(format!("plugin returned invalid JSON: {e}")))?;
                    Ok(Dispatch::Handled(v))
                }
                Ok(wit::DispatchMcp::NotHandled) => Ok(Dispatch::NotHandled),
                Err(e) => Err(plugin_err(e)),
            }
        }

        fn refresh(
            &self,
            _db: &crate::Axil,
            opts: RefreshOpts,
        ) -> Result<RefreshReport, AxilError> {
            let wit_opts = wit::RefreshOpts {
                if_stale: opts.if_stale,
                path: opts.path.map(|p| p.to_string_lossy().into_owned()),
            };
            let res = self.call_guest(|store, plugin| {
                plugin
                    .axil_plugin_extension()
                    .call_refresh(&mut *store, &wit_opts)
            })?;
            match res {
                Ok(r) => {
                    let mut report = RefreshReport::default().with_counts(
                        r.inspected as usize,
                        r.stale as usize,
                        r.refreshed as usize,
                    );
                    report.details = r.details;
                    Ok(report)
                }
                Err(e) => Err(plugin_err(e)),
            }
        }

        fn recall_for_file(
            &self,
            _db: &crate::Axil,
            path: &std::path::Path,
        ) -> Result<Vec<Hit>, AxilError> {
            let p = path.to_string_lossy().into_owned();
            let res = self.call_guest(|store, plugin| {
                plugin
                    .axil_plugin_extension()
                    .call_recall_for_file(&mut *store, &p)
            })?;
            match res {
                Ok(hits) => Ok(hits.into_iter().map(hit_from_wit).collect()),
                Err(e) => Err(plugin_err(e)),
            }
        }
    }

    fn trap_err(e: anyhow::Error) -> AxilError {
        AxilError::plugin(format!("wasm trap: {e}"))
    }

    fn plugin_err(e: wit::PluginError) -> AxilError {
        use wit::PluginError as P;
        match e {
            P::NotFound(m) => AxilError::NotFound(m),
            P::PermissionDenied(m) => AxilError::plugin(format!("permission denied: {m}")),
            P::PrefixViolation(m) => AxilError::plugin(format!("prefix violation: {m}")),
            P::ResourceExhausted(m) => AxilError::plugin(format!("resource exhausted: {m}")),
            P::Invalid(m) => AxilError::InvalidQuery(m),
            P::Internal(m) => AxilError::plugin(m),
        }
    }

    fn cli_surface_from_wit(s: wit::CliSurface) -> CliSurface {
        CliSurface::new(s.command, s.about).subcommands(s.subcommands.into_iter().map(|sub| {
            CliSubcommand::new(sub.name, sub.about).args(sub.args.into_iter().map(|a| {
                CliArg::new(a.name, a.about)
                    .required(a.required)
                    .takes_value(a.takes_value)
            }))
        }))
    }

    fn mcp_surface_from_wit(s: wit::McpSurface) -> McpSurface {
        McpSurface::new(
            s.tools
                .into_iter()
                .map(|t| {
                    let schema =
                        serde_json::from_str(&t.input_schema).unwrap_or(serde_json::Value::Null);
                    McpTool::new(t.name, t.description, schema)
                })
                .collect(),
        )
    }

    fn hit_from_wit(h: wit::Hit) -> Hit {
        let hit = Hit::new(h.table, h.id, h.score);
        match h.summary {
            Some(s) => hit.with_summary(s),
            None => hit,
        }
    }
}

/// Host-side implementation of the `axil:plugin` `host` interface — backs every
/// capability a plugin may call into Axil with, enforcing the
/// granted capability set and the plugin's declared table prefixes.
#[cfg(feature = "wasm-host")]
mod abi {
    use std::sync::{Arc, Weak};

    use crate::{Axil, AxilConfig, AxilError, RecordId};
    use serde_json::Value;

    use crate::runtime::bindings::axil::plugin::types as wit;

    /// Generates the `Capabilities` struct and its name<->field plumbing from a
    /// single list, so a new capability can't be added to one place (a struct
    /// field, the parser, `granted_names`, `ALL_NAMES`) and silently forgotten
    /// in another — they stay in lockstep by construction.
    macro_rules! capabilities {
        ($($field:ident => $name:literal),+ $(,)?) => {
            /// What a plugin is allowed to call into Axil with. Deny-by-default:
            /// a freshly-constructed `Capabilities` grants nothing — the grant,
            /// not the sandbox, is the trust decision.
            #[derive(Debug, Clone, Default)]
            pub struct Capabilities {
                $(pub $field: bool,)+
            }

            impl Capabilities {
                /// Grant everything — for trusted in-tree use and tests.
                pub fn all() -> Self {
                    Self { $($field: true,)+ }
                }

                /// Build a grant set from capability names (deny-by-default;
                /// unknown names are ignored).
                pub fn from_names<I, S>(names: I) -> Self
                where
                    I: IntoIterator<Item = S>,
                    S: AsRef<str>,
                {
                    let mut c = Self::default();
                    for name in names {
                        match name.as_ref() {
                            $($name => c.$field = true,)+
                            _ => {}
                        }
                    }
                    c
                }

                /// The granted capabilities as their canonical names (display).
                pub fn granted_names(&self) -> Vec<&'static str> {
                    let mut out = Vec::new();
                    $(if self.$field { out.push($name); })+
                    out
                }

                /// Every capability name a plugin may request (validation + help).
                pub const ALL_NAMES: &'static [&'static str] = &[$($name,)+];
            }
        };
    }

    capabilities! {
        records_read => "records.read",
        records_write => "records.write",
        recall => "recall",
        embed => "embed",
        graph => "graph",
        fts => "fts",
        config_read => "config.read",
    }

    /// How a plugin reaches the database it calls back into.
    enum DbRef {
        /// The plugin keeps the database open.
        Owned(Arc<Axil>),
        /// The database owns the plugin, which is registered into it, so the
        /// plugin must not keep it open: a strong reference back would be a
        /// cycle that never drops the database or releases its writer lock.
        Registered(Weak<Axil>),
    }

    /// Per-plugin host state threaded through Wasmtime as the store data. Holds
    /// the shared `Axil`, the plugin's granted capabilities, the table prefixes
    /// it owns (writes outside them are rejected), and a config snapshot for
    /// `config-get`.
    pub struct PluginState {
        db: DbRef,
        caps: Capabilities,
        prefixes: Vec<String>,
        config: AxilConfig,
        // WASI context with NO ambient access granted: no filesystem preopens,
        // no environment, no network sockets, and stdio sinks to null. Present
        // only so std-using guests instantiate. (Note: `wasi:clocks` and
        // `wasi:random` remain callable — they read host time/entropy without a
        // ctx grant — so the deny-by-default posture covers fs/net/env/stdio,
        // not the wall-clock/entropy surface.)
        wasi: wasmtime_wasi::WasiCtx,
        table: wasmtime_wasi::ResourceTable,
    }

    impl PluginState {
        /// Build host state for a plugin granted `caps` and owning `prefixes`.
        /// The plugin keeps `db` open; for a plugin that will be registered
        /// into `db` itself, use [`PluginState::for_registration`].
        pub fn new(
            db: Arc<Axil>,
            caps: Capabilities,
            prefixes: Vec<String>,
            config: AxilConfig,
        ) -> Self {
            Self::with_db(DbRef::Owned(db), caps, prefixes, config)
        }

        /// Build host state for a plugin that will be registered into `db`, the
        /// database it calls back into. The state holds `db` weakly, so dropping
        /// the database's last handle closes it even though it owns the plugin;
        /// a host call made after that fails with an internal error.
        pub fn for_registration(
            db: &Arc<Axil>,
            caps: Capabilities,
            prefixes: Vec<String>,
            config: AxilConfig,
        ) -> Self {
            let db = DbRef::Registered(Arc::downgrade(db));
            Self::with_db(db, caps, prefixes, config)
        }

        fn with_db(
            db: DbRef,
            caps: Capabilities,
            prefixes: Vec<String>,
            config: AxilConfig,
        ) -> Self {
            Self {
                db,
                caps,
                prefixes,
                config,
                wasi: wasmtime_wasi::WasiCtxBuilder::new().build(),
                table: wasmtime_wasi::ResourceTable::new(),
            }
        }

        /// Set the table prefixes this plugin may write to. Called by
        /// [`crate::runtime::WasmExtension::load`] from the guest's own
        /// `table-prefixes()` declaration — a plugin writes to exactly the
        /// tables it declares it owns.
        pub fn set_prefixes(&mut self, prefixes: Vec<String>) {
            self.prefixes = prefixes;
        }

        /// The database, while it is open.
        fn db(&self) -> Result<Arc<Axil>, wit::PluginError> {
            match &self.db {
                DbRef::Owned(db) => Ok(Arc::clone(db)),
                DbRef::Registered(db) => db.upgrade().ok_or_else(|| {
                    wit::PluginError::Internal("the plugin's database is closed".to_string())
                }),
            }
        }

        fn require(&self, granted: bool, cap: &str) -> Result<(), wit::PluginError> {
            if granted {
                Ok(())
            } else {
                Err(wit::PluginError::PermissionDenied(cap.to_string()))
            }
        }

        fn check_prefix(&self, table: &str) -> Result<(), wit::PluginError> {
            if self.prefixes.iter().any(|p| table.starts_with(p.as_str())) {
                Ok(())
            } else {
                Err(wit::PluginError::PrefixViolation(format!(
                    "table `{table}` is outside this plugin's declared prefixes"
                )))
            }
        }
    }

    impl wasmtime_wasi::WasiView for PluginState {
        fn table(&mut self) -> &mut wasmtime_wasi::ResourceTable {
            &mut self.table
        }
        fn ctx(&mut self) -> &mut wasmtime_wasi::WasiCtx {
            &mut self.wasi
        }
    }

    /// Map a core error to the stable plugin-error enum the guest sees.
    fn to_wit_err(e: AxilError) -> wit::PluginError {
        match e {
            AxilError::NotFound(m) => wit::PluginError::NotFound(m),
            other => wit::PluginError::Internal(other.to_string()),
        }
    }

    fn parse_json(s: &str) -> Result<Value, wit::PluginError> {
        serde_json::from_str(s)
            .map_err(|e| wit::PluginError::Invalid(format!("payload is not valid JSON: {e}")))
    }

    fn record_to_json(data: &Value) -> String {
        serde_json::to_string(data).unwrap_or_else(|_| "null".to_string())
    }

    /// Whether a dotted config key reaches a secret that must never be exposed to
    /// a plugin via `config-get`, even with `config.read`. Denies the `llm`
    /// credential section (and its `api_key`) and any leaf segment that names a
    /// credential.
    fn is_secret_config_key(key: &str) -> bool {
        let k = key.trim().to_ascii_lowercase();
        // The [llm] section holds api_key; deny the table itself (its Debug dump
        // would include the key) and the key path.
        if k == "llm" || k.starts_with("llm.api_key") {
            return true;
        }
        let last = k.rsplit('.').next().unwrap_or(k.as_str());
        matches!(
            last,
            "api_key" | "apikey" | "secret" | "token" | "password" | "passwd"
        ) || last.ends_with("_key")
            || last.ends_with("_secret")
            || last.ends_with("_token")
    }

    // The `types` interface defines only data types, but bindgen still emits an
    // (empty) Host trait for it that the store data must satisfy.
    impl crate::runtime::bindings::axil::plugin::types::Host for PluginState {}

    impl crate::runtime::bindings::axil::plugin::host::Host for PluginState {
        fn insert(
            &mut self,
            table: String,
            data: String,
        ) -> Result<String, wit::PluginError> {
            (|| {
                self.require(self.caps.records_write, "records.write")?;
                self.check_prefix(&table)?;
                let value = parse_json(&data)?;
                let rec = self.db()?.insert(&table, value).map_err(to_wit_err)?;
                Ok(rec.id.to_string())
            })()
        }

        fn get(
            &mut self,
            id: String,
        ) -> Result<Option<String>, wit::PluginError> {
            (|| {
                self.require(self.caps.records_read, "records.read")?;
                let rec = self.db()?.get(&RecordId(id)).map_err(to_wit_err)?;
                Ok(rec.map(|r| record_to_json(&r.data)))
            })()
        }

        fn update(
            &mut self,
            id: String,
            data: String,
        ) -> Result<(), wit::PluginError> {
            (|| {
                self.require(self.caps.records_write, "records.write")?;
                let rid = RecordId(id);
                let existing = self
                    .db()?
                    .get(&rid)
                    .map_err(to_wit_err)?
                    .ok_or_else(|| wit::PluginError::NotFound(format!("record {}", rid)))?;
                self.check_prefix(&existing.table)?;
                let value = parse_json(&data)?;
                self.db()?.update(&rid, value).map_err(to_wit_err)?;
                Ok(())
            })()
        }

        fn delete(&mut self, id: String) -> Result<bool, wit::PluginError> {
            (|| {
                self.require(self.caps.records_write, "records.write")?;
                let rid = RecordId(id);
                if let Some(existing) = self.db()?.get(&rid).map_err(to_wit_err)? {
                    self.check_prefix(&existing.table)?;
                }
                self.db()?.delete(&rid).map_err(to_wit_err)
            })()
        }

        fn list_records(
            &mut self,
            table: String,
        ) -> Result<Vec<String>, wit::PluginError> {
            (|| {
                self.require(self.caps.records_read, "records.read")?;
                // Reads are NOT prefix-constrained — the WIT scopes only *writes*
                // to the plugin's prefixes (`records.read` is the trust decision,
                // matching get/recall/neighbors/fts). Gating list here while
                // leaving get ungated was an inconsistency; both are now
                // capability-gated only.
                let recs = self.db()?.list(&table).map_err(to_wit_err)?;
                Ok(recs.iter().map(|r| record_to_json(&r.data)).collect())
            })()
        }

        fn recall(
            &mut self,
            query: String,
            top_k: u32,
        ) -> Result<Vec<wit::Hit>, wit::PluginError> {
            (|| {
                self.require(self.caps.recall, "recall")?;
                let hits = self
                    .db()?
                    .recall(&query, top_k as usize, None)
                    .map_err(to_wit_err)?
                    .into_iter()
                    .map(|r| wit::Hit {
                        table: r.record.table,
                        id: r.record.id.to_string(),
                        summary: None,
                        score: r.score,
                    })
                    .collect();
                Ok(hits)
            })()
        }

        fn embed_text(
            &mut self,
            text: String,
        ) -> Result<Vec<f32>, wit::PluginError> {
            (|| {
                self.require(self.caps.embed, "embed")?;
                // Stored-text side: what a plugin keeps or compares with its
                // own texts. Searching memory goes through `recall`.
                self.db()?.embed_passage(&text).map_err(to_wit_err)
            })()
        }

        fn relate(
            &mut self,
            source: String,
            edge_type: String,
            target: String,
            props: String,
        ) -> Result<String, wit::PluginError> {
            (|| {
                self.require(self.caps.graph, "graph")?;
                let from = RecordId(source);
                let to = RecordId(target);
                let props = parse_json(&props)?;
                let id = self
                    .db()?
                    .relate(&from, &edge_type, &to, Some(props))
                    .map_err(to_wit_err)?;
                Ok(id.to_string())
            })()
        }

        fn neighbors(
            &mut self,
            id: String,
            edge_type: Option<String>,
            dir: wit::Direction,
        ) -> Result<Vec<String>, wit::PluginError> {
            (|| {
                self.require(self.caps.graph, "graph")?;
                let direction = match dir {
                    wit::Direction::Out => crate::Direction::Out,
                    wit::Direction::In => crate::Direction::In,
                    wit::Direction::Both => crate::Direction::Both,
                };
                let recs = self
                    .db()?
                    .neighbors(&RecordId(id), edge_type.as_deref(), direction)
                    .map_err(to_wit_err)?;
                Ok(recs.iter().map(|r| r.id.to_string()).collect())
            })()
        }

        fn fts_search(
            &mut self,
            query: String,
            limit: u32,
        ) -> Result<Vec<wit::Hit>, wit::PluginError> {
            (|| {
                self.require(self.caps.fts, "fts")?;
                let hits = self
                    .db()?
                    .search_text(&query, limit as usize)
                    .map_err(to_wit_err)?
                    .into_iter()
                    .map(|(rec, score)| wit::Hit {
                        table: rec.table,
                        id: rec.id.to_string(),
                        summary: None,
                        score,
                    })
                    .collect();
                Ok(hits)
            })()
        }

        fn config_get(
            &mut self,
            key: String,
        ) -> Result<Option<String>, wit::PluginError> {
            (|| {
                self.require(self.caps.config_read, "config.read")?;
                // `config.read` is a benign read capability in the docs, so it
                // must NOT expose credentials. Deny secret keys outright;
                // `get_config_value` additionally returns None for non-leaf
                // (table/array) keys so a plugin can't dump a whole subtree
                // (e.g. `[llm]`) to read the api_key indirectly.
                if is_secret_config_key(&key) {
                    return Ok(None);
                }
                Ok(crate::get_config_value(&self.config, &key))
            })()
        }

        fn log(&mut self, level: wit::LogLevel, message: String) {
            let lvl = match level {
                wit::LogLevel::Trace => "TRACE",
                wit::LogLevel::Debug => "DEBUG",
                wit::LogLevel::Info => "INFO",
                wit::LogLevel::Warn => "WARN",
                wit::LogLevel::Error => "ERROR",
            };
            crate::diagln!("[plugin {lvl}] {message}");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::runtime::bindings::axil::plugin::host::Host;

        fn state(caps: Capabilities) -> (PluginState, tempfile::TempDir) {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(Axil::open(dir.path().join("t.axil")).build().unwrap());
            let st = PluginState::new(
                db,
                caps,
                vec!["_plug_".to_string()],
                AxilConfig::default(),
            );
            (st, dir)
        }

        #[test]
        fn insert_get_roundtrip_within_prefix() {
            let (mut st, _d) = state(Capabilities::all());
            let id = st
                .insert("_plug_notes".into(), r#"{"k":"v"}"#.into())
                .unwrap();
            let got = st.get(id).unwrap().unwrap();
            assert!(got.contains("\"k\""));
        }

        #[test]
        fn write_outside_prefix_is_rejected() {
            let (mut st, _d) = state(Capabilities::all());
            let err = st.insert("decisions".into(), "{}".into()).unwrap_err();
            assert!(matches!(err, wit::PluginError::PrefixViolation(_)));
        }

        #[test]
        fn missing_capability_is_denied() {
            // records_write not granted.
            let (mut st, _d) = state(Capabilities {
                records_read: true,
                ..Capabilities::default()
            });
            let err = st.insert("_plug_x".into(), "{}".into()).unwrap_err();
            assert!(matches!(err, wit::PluginError::PermissionDenied(_)));
        }

        #[test]
        fn invalid_json_is_reported() {
            let (mut st, _d) = state(Capabilities::all());
            let err = st.insert("_plug_x".into(), "not json".into()).unwrap_err();
            assert!(matches!(err, wit::PluginError::Invalid(_)));
        }

        #[test]
        fn recall_capability_gated() {
            let (mut st, _d) = state(Capabilities::all());
            // No semantic backend in this build → empty, but the call succeeds.
            let hits = st.recall("anything".into(), 5).unwrap();
            assert!(hits.is_empty());

            let (mut st2, _d2) = state(Capabilities::default());
            assert!(matches!(
                st2.recall("x".into(), 5).unwrap_err(),
                wit::PluginError::PermissionDenied(_)
            ));
        }

        #[test]
        fn config_get_reads_snapshot() {
            let (mut st, _d) = state(Capabilities::all());
            // A known default key resolves; an unknown key is None.
            assert!(st
                .config_get("timeseries.full_retention_days".into())
                .unwrap()
                .is_some());
            assert!(st.config_get("nope.nope".into()).unwrap().is_none());
        }

        #[test]
        fn config_get_denies_secrets() {
            use super::is_secret_config_key;
            // Credentials and the whole [llm] table are off-limits even with
            // config.read; non-secret leaves are fine.
            assert!(is_secret_config_key("llm.api_key"));
            assert!(is_secret_config_key("llm"));
            assert!(is_secret_config_key("some.access_token"));
            assert!(is_secret_config_key("foo.client_secret"));
            assert!(is_secret_config_key("DB.PASSWORD"));
            assert!(!is_secret_config_key("llm.model"));
            assert!(!is_secret_config_key("timeseries.full_retention_days"));

            // And the host method returns None for a secret key even when
            // config.read is granted.
            let (mut st, _d) = state(Capabilities::all());
            assert!(st.config_get("llm.api_key".into()).unwrap().is_none());
        }
    }
}

/// Whether this build embeds the WASM runtime (the `wasm-host` feature).
///
/// Always available so a host can branch on runtime support without a `cfg`.
pub const fn wasm_host_enabled() -> bool {
    cfg!(feature = "wasm-host")
}

#[cfg(all(test, feature = "wasm-host"))]
mod tests {
    use super::*;

    #[test]
    fn host_builds() {
        assert!(WasmHost::new().is_ok());
        assert!(wasm_host_enabled());
    }

    #[test]
    fn rejects_a_core_module() {
        // A raw core module is not a component — the component loader must
        // reject it rather than silently treating it as one.
        let host = WasmHost::new().unwrap();
        let core_module = wat::parse_str("(module)").unwrap();
        assert!(host.load_component(&core_module).is_err());
    }

    #[test]
    fn loads_a_trivial_component() {
        // The smallest valid component compiles + validates.
        let host = WasmHost::new().unwrap();
        let component = wat::parse_str("(component)").unwrap();
        assert!(host.load_component(&component).is_ok());
    }

    #[test]
    fn rejects_garbage_bytes() {
        let host = WasmHost::new().unwrap();
        assert!(host.load_component(b"not wasm at all").is_err());
    }

    #[test]
    fn host_imports_link_cleanly() {
        // add_to_linker must register every host import (all 12 functions + the
        // types Host) without a name clash or missing impl. This is the host
        // half of the load path; full instantiation additionally requires a
        // guest that exports the `extension` interface (the hello guest).
        let host = WasmHost::new().unwrap();
        assert!(host.host_linker().is_ok());
    }

    #[test]
    fn module_cache_populates_then_reuses() {
        // First load compiles + writes the artifact; the second is served from
        // the cache. We can't observe "no Cranelift" directly, but the file's
        // presence (with the 32-byte content tag + a serialized body) and a
        // clean second load prove the round-trip.
        let host = WasmHost::new().unwrap();
        let bytes = wat::parse_str("(component)").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("p.cwasm");
        assert!(!cache.exists());

        host.load_component_cached(&bytes, &cache).unwrap();
        let len1 = std::fs::metadata(&cache).unwrap().len();
        assert!(len1 > 32, "cache artifact carries the content tag + body");

        // Reuse: deserializes from cache, succeeds, file unchanged.
        host.load_component_cached(&bytes, &cache).unwrap();
        assert_eq!(std::fs::metadata(&cache).unwrap().len(), len1);
    }

    #[test]
    fn module_cache_recompiles_on_content_change() {
        // A cache file whose content tag doesn't match the source is never
        // deserialized (the unsafe path is gated on the SHA-256) — it recompiles
        // and overwrites, so a stale/foreign artifact is self-healing.
        let host = WasmHost::new().unwrap();
        let bytes = wat::parse_str("(component)").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("p.cwasm");
        std::fs::write(&cache, vec![0u8; 64]).unwrap(); // wrong tag + garbage body

        // Must not touch the unsafe deserialize (tag mismatch); recompiles clean.
        host.load_component_cached(&bytes, &cache).unwrap();
        let body = std::fs::read(&cache).unwrap();
        assert!(body.len() > 64, "stale artifact was rewritten with a real one");
    }

    #[test]
    fn abi_version_parses_from_export_name() {
        let v = AbiVersion::from_export_name("axil:plugin/extension@1.0.0").unwrap();
        assert_eq!((v.major, v.minor, v.patch), (1, 0, 0));
        // Tolerates a 2-component version and a build suffix.
        let v2 = AbiVersion::from_export_name("axil:plugin/extension@2.3").unwrap();
        assert_eq!((v2.major, v2.minor, v2.patch), (2, 3, 0));
        let v3 = AbiVersion::from_export_name("axil:plugin/extension@1.0.5+meta").unwrap();
        assert_eq!((v3.major, v3.minor, v3.patch), (1, 0, 5));
        // A non-plugin interface name is not a version.
        assert!(AbiVersion::from_export_name("wasi:cli/run@0.2.3").is_none());
    }

    #[test]
    fn check_abi_accepts_a_matching_plugin() {
        // The hello fixture is built against axil:plugin@1.0.0 — the host's own.
        let host = WasmHost::new().unwrap();
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/hello-guest.component.wasm"
        ))
        .expect("fixture present");
        let component = host.load_component(&bytes).unwrap();
        let v = host.check_abi(&component).expect("1.0.0 is supported");
        assert_eq!((v.major, v.minor), (HOST_ABI_MAJOR, HOST_ABI_MINOR));
    }

    #[test]
    fn check_abi_rejects_a_non_plugin_component() {
        // An empty component exports no axil:plugin/extension — not a plugin.
        let host = WasmHost::new().unwrap();
        let bytes = wat::parse_str("(component)").unwrap();
        let component = host.load_component(&bytes).unwrap();
        let err = host.check_abi(&component).unwrap_err().to_string();
        assert!(err.contains("not an Axil plugin"), "got: {err}");
    }

    #[test]
    fn module_cache_tolerates_unwritable_dir() {
        // Best-effort: if the cache can't be written (parent is a *file*, not a
        // dir), the load still succeeds by compiling — caching never gates
        // correctness.
        let host = WasmHost::new().unwrap();
        let bytes = wat::parse_str("(component)").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let cache = blocker.join("p.cwasm"); // parent is a file → create_dir_all fails
        assert!(host.load_component_cached(&bytes, &cache).is_ok());
    }
}

#[cfg(all(test, not(feature = "wasm-host")))]
mod tests {
    #[test]
    fn default_build_has_no_runtime() {
        assert!(!super::wasm_host_enabled());
    }
}
