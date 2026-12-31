use parking_lot::RwLock;
use std::collections::HashMap;
#[cfg(feature = "embed")]
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::vector::models::EmbeddingModel;
#[cfg(feature = "embed")]
use crate::vector::models::PoolingStrategy;

/// Environment variable: override ONNX session pool size.
///
/// Each pooled session owns an independent ONNX runtime state — including
/// its own GPU memory allocation — so N sessions = N concurrent embeds at
/// the cost of N × model-size VRAM.
///
/// Defaults to 1. **Only raise this on CPU workloads.** Empirically,
/// pool > 1 *hurts* on a single CUDA device: the GPU is already the
/// real bottleneck, and multiple sessions on the same device just add
/// memory pressure and context-switch overhead on top of an already-
/// serialized hardware queue. On CPU, where N worker threads can truly
/// run N forward passes in parallel, a pool matching the worker count
/// (e.g. `AXIL_EMBED_SESSIONS=8`) removes the single-mutex bottleneck.
#[cfg(feature = "embed")]
const EMBED_POOL_ENV: &str = "AXIL_EMBED_SESSIONS";

/// Text-to-vector embedder.
///
/// When the `embed` feature is enabled, loads an ONNX model + tokenizer and
/// runs local inference. Without the feature, all methods return an error
/// directing users to provide pre-computed vectors.
///
/// Holds a pool of ONNX sessions sized by the `AXIL_EMBED_SESSIONS` env var
/// (default 1). Each call to `embed`/`embed_batch` takes exclusive use of
/// one session via `acquire_session` — round-robin with try-lock fallback,
/// so N parallel workers can run N concurrent forward passes on a pool of
/// N sessions with no contention.
pub struct Embedder {
    model: EmbeddingModel,
    #[cfg(feature = "embed")]
    files: ModelFiles,
    /// Sessions and tokenizer, loaded by the first embed. Most processes that
    /// attach the vector engine (fts, boot, get, the hooks' counts) never
    /// embed, and building an ONNX session costs ~150 ms.
    #[cfg(feature = "embed")]
    runtime: std::sync::OnceLock<Result<Runtime, String>>,
}

/// Where a model's files are, checked to exist when the embedder is created.
#[cfg(feature = "embed")]
struct ModelFiles {
    model: std::path::PathBuf,
    tokenizer: std::path::PathBuf,
    pool_size: usize,
}

/// A model's loaded ONNX sessions and tokenizer.
#[cfg(feature = "embed")]
struct Runtime {
    sessions: Vec<parking_lot::Mutex<ort::session::Session>>,
    next_session: AtomicUsize,
    tokenizer: tokenizers::Tokenizer,
    /// Whether the loaded ONNX model declares a `token_type_ids` input.
    /// BERT-family models (BGE) do; ModernBERT (gte-modernbert-base) does
    /// not — binding an undeclared input causes `Invalid input name`.
    accepts_token_type_ids: bool,
}

#[cfg(feature = "embed")]
impl Runtime {
    fn load(model: &EmbeddingModel, files: &ModelFiles) -> Result<Self, String> {
        // Side by side: for a model of many languages each takes a second.
        let (runtime, tokenizer) = std::thread::scope(|scope| {
            let tokenizer = scope.spawn(|| super::tokenizer::load(&files.tokenizer));
            (Self::load_sessions(files), tokenizer.join())
        });
        let (sessions, accepts_token_type_ids) = runtime?;
        let mut tokenizer =
            tokenizer.map_err(|_| "failed to load tokenizer: it panicked".to_string())??;

        // Enforce truncation to the model's max sequence length.
        let truncation = tokenizers::TruncationParams {
            max_length: model.max_seq_len(),
            ..Default::default()
        };
        tokenizer
            .with_truncation(Some(truncation))
            .map_err(|e| format!("failed to set truncation: {e}"))?;

        if files.pool_size > 1 {
            crate::diagln!("[axil-vector] session pool size = {}", files.pool_size);
        }

        Ok(Self {
            sessions,
            next_session: AtomicUsize::new(0),
            tokenizer,
            accepts_token_type_ids,
        })
    }

    /// The sessions, and whether the model takes `token_type_ids`.
    #[allow(clippy::type_complexity)]
    fn load_sessions(
        files: &ModelFiles,
    ) -> Result<(Vec<parking_lot::Mutex<ort::session::Session>>, bool), String> {
        // Build `pool_size` independent sessions. Each owns its own GPU
        // memory, so multiple workers can run forward passes concurrently
        // without contending on a shared mutex.
        //
        // The first session logs whether CUDA was available; subsequent
        // ones re-use the same decision path silently. If CUDA fails on
        // session 1 we fall back to CPU for the whole pool to avoid a
        // half-GPU half-CPU surprise at runtime.
        let mut sessions: Vec<parking_lot::Mutex<ort::session::Session>> =
            Vec::with_capacity(files.pool_size);
        let mut accepts_token_type_ids = false;
        for i in 0..files.pool_size {
            let session = build_session(&files.model, i == 0)?;
            if i == 0 {
                accepts_token_type_ids = session
                    .inputs
                    .iter()
                    .any(|input| input.name == "token_type_ids");
            }
            sessions.push(parking_lot::Mutex::new(session));
        }

        Ok((sessions, accepts_token_type_ids))
    }

    /// Return one of the pooled sessions with exclusive access. Tries each
    /// slot with `try_lock` once; if every slot is busy, blocks on the
    /// round-robin target so the pool degrades gracefully under contention
    /// rather than starving.
    fn acquire_session(&self) -> parking_lot::MutexGuard<'_, ort::session::Session> {
        if self.sessions.len() == 1 {
            return self.sessions[0].lock();
        }
        let start = self.next_session.fetch_add(1, Ordering::Relaxed) % self.sessions.len();
        for i in 0..self.sessions.len() {
            let idx = (start + i) % self.sessions.len();
            if let Some(guard) = self.sessions[idx].try_lock() {
                return guard;
            }
        }
        // All busy — block on the round-robin target.
        self.sessions[start].lock()
    }
}

/// `prefix` then `text`, without a copy when there is no prefix.
fn prefixed<'a>(prefix: &str, text: &'a str) -> std::borrow::Cow<'a, str> {
    if prefix.is_empty() {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(format!("{prefix}{text}"))
    }
}

impl Embedder {
    /// Create a new embedder for the given model.
    ///
    /// With `embed` feature: checks the model and tokenizer files exist; the
    /// first embed loads them. Without: succeeds immediately (embed() will
    /// return a clear error at call time).
    ///
    /// The session pool size is controlled by the `AXIL_EMBED_SESSIONS` env
    /// var (default 1). Set to N > 1 to allow N concurrent embeds at the
    /// cost of N × model-size GPU memory.
    pub fn new(model: EmbeddingModel) -> Result<Self, String> {
        #[cfg(feature = "embed")]
        {
            let pool_size = env_pool_size();
            Self::new_with_pool(model, pool_size)
        }

        #[cfg(not(feature = "embed"))]
        {
            // Without the embed feature, no model files are needed.
            // embed() will return a clear error directing users to
            // rebuild with the feature or use pre-computed vectors.
            Ok(Self { model })
        }
    }

    /// Create a new embedder with an explicit session-pool size.
    ///
    /// Bypasses the `AXIL_EMBED_SESSIONS` env var — useful in tests and
    /// benchmarks where you want a fixed, reproducible pool size.
    #[cfg(feature = "embed")]
    pub fn new_with_pool(model: EmbeddingModel, pool_size: usize) -> Result<Self, String> {
        let pool_size = pool_size.max(1);

        let (model_file, tokenizer_file) = match &model {
            EmbeddingModel::Custom { path, .. } if model.is_custom() => {
                let dir = path.parent().ok_or_else(|| {
                    format!(
                        "cannot determine directory for custom model: {}",
                        path.display()
                    )
                })?;
                (path.clone(), dir.join("tokenizer.json"))
            }
            _ => {
                let dir = model
                    .model_dir()
                    .ok_or_else(|| "cannot resolve model directory".to_string())?;
                (dir.join("model.onnx"), dir.join("tokenizer.json"))
            }
        };

        if !model_file.exists() {
            return Err(format!(
                "model file not found: {}. Run `axil model-download {}`",
                model_file.display(),
                model.name()
            ));
        }

        if !tokenizer_file.exists() {
            return Err(format!(
                "tokenizer.json not found at {}",
                tokenizer_file.display()
            ));
        }

        Ok(Self {
            model,
            files: ModelFiles {
                model: model_file,
                tokenizer: tokenizer_file,
                pool_size,
            },
            runtime: std::sync::OnceLock::new(),
        })
    }

    /// The loaded sessions and tokenizer, loading them on first use.
    /// Concurrent first callers wait for one load; a failed load is kept, so
    /// every later embed reports the same error.
    #[cfg(feature = "embed")]
    fn runtime(&self) -> Result<&Runtime, String> {
        self.runtime
            .get_or_init(|| Runtime::load(&self.model, &self.files))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Output vector dimensions for the loaded model.
    pub fn dimensions(&self) -> usize {
        self.model.dimensions()
    }

    /// Model name.
    pub fn model_name(&self) -> &str {
        self.model.name()
    }

    /// The model this embeds with.
    pub(crate) fn model(&self) -> &EmbeddingModel {
        &self.model
    }

    /// Embed a search query, with the model's query prefix.
    pub fn embed_query(&self, text: &str) -> Result<Vec<f32>, String> {
        self.embed(&prefixed(self.model.query_prefix(), text))
    }

    /// Embed stored text, with the model's document prefix.
    pub fn embed_document(&self, text: &str) -> Result<Vec<f32>, String> {
        self.embed(&prefixed(self.model.document_prefix(), text))
    }

    /// Batch form of [`Embedder::embed_document`].
    #[cfg(feature = "embed")]
    pub fn embed_documents_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let prefix = self.model.document_prefix();
        if prefix.is_empty() {
            return self.embed_batch_impl(texts);
        }
        let owned: Vec<String> = texts.iter().map(|t| format!("{prefix}{t}")).collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        self.embed_batch_impl(&refs)
    }

    /// Embed a single text string into a vector.
    ///
    /// Pipeline: tokenize (with truncation) → ONNX inference → pool → L2 normalize.
    pub fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        #[cfg(feature = "embed")]
        {
            self.embed_impl(text)
        }

        #[cfg(not(feature = "embed"))]
        {
            let _ = text;
            Err(format!(
                "local embedding requires the `embed` feature. \
                 Rebuild with `--features embed`, \
                 or provide pre-computed vectors via add_vector(). Model: {}",
                self.model.name()
            ))
        }
    }

    #[cfg(feature = "embed")]
    fn embed_impl(&self, text: &str) -> Result<Vec<f32>, String> {
        use ort::value::Tensor;

        let runtime = self.runtime()?;
        // Tokenize (truncated to model's max_seq_len).
        let encoding = runtime
            .tokenizer
            .encode(text, true)
            .map_err(|e| format!("tokenization failed: {e}"))?;

        let token_ids: Vec<i64> = encoding.get_ids().iter().map(|&id| id as i64).collect();
        let attention_mask: Vec<i64> = encoding
            .get_attention_mask()
            .iter()
            .map(|&m| m as i64)
            .collect();
        let token_type_ids: Vec<i64> = encoding.get_type_ids().iter().map(|&t| t as i64).collect();

        let seq_len = token_ids.len();

        let input_ids = Tensor::<i64>::from_array(([1, seq_len], token_ids))
            .map_err(|e| format!("input_ids tensor error: {e}"))?;
        let attention = Tensor::<i64>::from_array(([1, seq_len], attention_mask.clone()))
            .map_err(|e| format!("attention_mask tensor error: {e}"))?;

        // Run ONNX inference. Copy output data while lock is held,
        // then release before pooling (pure CPU work). ModernBERT-family
        // models reject `token_type_ids` (no segment embeddings); only
        // bind it when the model declared the input.
        let data: Vec<f32> = {
            let mut session = runtime.acquire_session();
            let outputs = if runtime.accepts_token_type_ids {
                let type_ids = Tensor::<i64>::from_array(([1, seq_len], token_type_ids))
                    .map_err(|e| format!("token_type_ids tensor error: {e}"))?;
                session.run(ort::inputs![
                    "input_ids" => input_ids,
                    "attention_mask" => attention,
                    "token_type_ids" => type_ids,
                ])
            } else {
                session.run(ort::inputs![
                    "input_ids" => input_ids,
                    "attention_mask" => attention,
                ])
            }
            .map_err(|e| format!("ONNX inference failed: {e}"))?;

            let output = outputs.iter().next().ok_or("model produced no outputs")?.1;
            let (_shape, tensor_data): (_, &[f32]) = output
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("failed to extract output tensor: {e}"))?;
            tensor_data.to_vec()
        }; // session lock released here

        let dims = self.model.dimensions();
        let total = data.len();
        if total < dims {
            return Err(format!(
                "output tensor too small: {total} elements, expected at least {dims}"
            ));
        }

        // Pool hidden states into a single vector based on model's strategy.
        let mut embedding = match self.model.pooling() {
            PoolingStrategy::Cls => {
                // First token's hidden state: data[0..dims].
                data[..dims].to_vec()
            }
            PoolingStrategy::Mean => {
                // Average all token hidden states, weighted by attention mask.
                // data layout: [token_0[0..dims], token_1[0..dims], ...]
                let mut avg = vec![0.0f32; dims];
                let mut count = 0.0f32;
                for (t, &mask) in attention_mask.iter().enumerate() {
                    if mask == 1 {
                        let offset = t * dims;
                        if offset + dims <= total {
                            for (i, v) in avg.iter_mut().enumerate() {
                                *v += data[offset + i];
                            }
                            count += 1.0;
                        }
                    }
                }
                if count > 0.0 {
                    for v in &mut avg {
                        *v /= count;
                    }
                }
                avg
            }
        };

        // L2 normalize in place.
        l2_normalize(&mut embedding);

        Ok(embedding)
    }

    /// Batch embed multiple texts, in as few ONNX inference calls as memory
    /// and padding allow.
    ///
    /// Texts are tokenized together and split into calls of similar length,
    /// so short texts are not padded to a long one, each call under a cap on
    /// attention memory and on padded tokens (see [`BatchLimits`]); a text
    /// over a cap runs alone. Results come back in input order.
    #[cfg(feature = "embed")]
    pub fn embed_batch_impl(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        self.embed_batch_within(texts, BatchLimits::DEFAULT)
    }

    #[cfg(feature = "embed")]
    fn embed_batch_within(
        &self,
        texts: &[&str],
        limits: BatchLimits,
    ) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        if texts.len() == 1 {
            return self.embed_impl(texts[0]).map(|v| vec![v]);
        }

        let runtime = self.runtime()?;
        let encodings = runtime
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(|e| format!("batch tokenization failed: {e}"))?;

        let lengths: Vec<usize> = encodings.iter().map(|e| e.get_ids().len()).collect();
        let mut results: Vec<Vec<f32>> = vec![Vec::new(); encodings.len()];
        for group in plan_batches(&lengths, limits) {
            self.run_group(runtime, &encodings, &group, &mut results)?;
        }
        Ok(results)
    }

    /// One ONNX call over the encodings at `indices`, padded to the longest of
    /// them; each embedding lands at its index in `results`.
    #[cfg(feature = "embed")]
    fn run_group(
        &self,
        runtime: &Runtime,
        encodings: &[tokenizers::Encoding],
        indices: &[usize],
        results: &mut [Vec<f32>],
    ) -> Result<(), String> {
        use ort::value::Tensor;

        let batch_size = indices.len();
        let max_len = indices
            .iter()
            .map(|&i| encodings[i].get_ids().len())
            .max()
            .unwrap_or(0);
        let dims = self.model.dimensions();

        // Pad to max_len and flatten into batch tensors
        let mut all_ids = vec![0i64; batch_size * max_len];
        let mut all_mask = vec![0i64; batch_size * max_len];
        let mut all_types = vec![0i64; batch_size * max_len];

        for (row, &i) in indices.iter().enumerate() {
            let enc = &encodings[i];
            let ids = enc.get_ids();
            let mask = enc.get_attention_mask();
            let types = enc.get_type_ids();
            let offset = row * max_len;
            for j in 0..ids.len() {
                all_ids[offset + j] = ids[j] as i64;
                all_mask[offset + j] = mask[j] as i64;
                all_types[offset + j] = types[j] as i64;
            }
        }

        let input_ids = Tensor::<i64>::from_array(([batch_size, max_len], all_ids))
            .map_err(|e| format!("batch input_ids tensor error: {e}"))?;
        let attention = Tensor::<i64>::from_array(([batch_size, max_len], all_mask.clone()))
            .map_err(|e| format!("batch attention_mask tensor error: {e}"))?;

        // One ONNX inference call for the group. ModernBERT-family models
        // reject `token_type_ids`; only bind it when the model declared the
        // input.
        let data: Vec<f32> = {
            let mut session = runtime.acquire_session();
            let outputs = if runtime.accepts_token_type_ids {
                let type_ids = Tensor::<i64>::from_array(([batch_size, max_len], all_types))
                    .map_err(|e| format!("batch token_type_ids tensor error: {e}"))?;
                session.run(ort::inputs![
                    "input_ids" => input_ids,
                    "attention_mask" => attention,
                    "token_type_ids" => type_ids,
                ])
            } else {
                session.run(ort::inputs![
                    "input_ids" => input_ids,
                    "attention_mask" => attention,
                ])
            }
            .map_err(|e| format!("batch ONNX inference failed: {e}"))?;

            let output = outputs.iter().next().ok_or("model produced no outputs")?.1;
            let (_shape, tensor_data): (_, &[f32]) = output
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("failed to extract batch output tensor: {e}"))?;
            tensor_data.to_vec()
        }; // session lock released here

        // Pool each sample in the batch (pure CPU, no lock needed)
        let stride = max_len * dims; // elements per sample
        for (row, &i) in indices.iter().enumerate() {
            let sample_offset = row * stride;
            let mask_offset = row * max_len;

            if sample_offset + stride > data.len() {
                return Err(format!(
                    "batch output too small: sample {row} needs offset {} but only {} elements",
                    sample_offset + stride,
                    data.len()
                ));
            }

            let sample_data = &data[sample_offset..sample_offset + stride];
            let sample_mask = &all_mask[mask_offset..mask_offset + max_len];

            let mut embedding = match self.model.pooling() {
                PoolingStrategy::Cls => sample_data[..dims].to_vec(),
                PoolingStrategy::Mean => {
                    let mut avg = vec![0.0f32; dims];
                    let mut count = 0.0f32;
                    for (t, &mask) in sample_mask.iter().enumerate() {
                        if mask == 1 {
                            let off = t * dims;
                            if off + dims <= stride {
                                for (j, v) in avg.iter_mut().enumerate() {
                                    *v += sample_data[off + j];
                                }
                                count += 1.0;
                            }
                        }
                    }
                    if count > 0.0 {
                        for v in &mut avg {
                            *v /= count;
                        }
                    }
                    avg
                }
            };

            l2_normalize(&mut embedding);
            results[i] = embedding;
        }

        Ok(())
    }
}

/// Caps on one batched inference call, in tokens.
///
/// Every text in a call is padded to the call's longest, and the model runs
/// over the padded positions as well as the real ones.
#[cfg(any(feature = "embed", test))]
#[derive(Debug, Clone, Copy)]
struct BatchLimits {
    /// Cap on `texts × longest²`. Attention memory grows with the batch size
    /// times the square of its longest sequence: padding a batch of long
    /// texts to 8,192 tokens (nomic, bge-m3) OOM-killed a 16 GB machine.
    attention: usize,
    /// Cap on `texts × longest`, the positions the model computes over.
    padded_tokens: usize,
}

#[cfg(any(feature = "embed", test))]
impl BatchLimits {
    /// A single text over a cap still runs, alone.
    const DEFAULT: Self = match cfg!(any(feature = "cuda", feature = "directml")) {
        true => Self::FOR_GPU,
        false => Self::FOR_CPU,
    };

    /// 16 texts of 512 tokens per call, by either cap.
    const FOR_GPU: Self = Self {
        attention: 16 * 512 * 512,
        padded_tokens: 16 * 512,
    };

    /// One text of 512 tokens per call, or 16 of 128. A processor gains
    /// nothing from more, and the session keeps the memory of its largest
    /// call: indexing axum took 640 MB and 29 s with [`Self::FOR_GPU`], 305 MB
    /// and 23 s with this.
    const FOR_CPU: Self = Self {
        attention: 512 * 512,
        padded_tokens: 4 * 512,
    };
}

/// Splits texts, given their token lengths, into inference calls; returns
/// each call's indices into `lengths`, every index in exactly one call.
///
/// Texts are taken shortest first. A call closes before a text that would
/// break a cap in `limits`, or that would pad the call to more than 5/4 of
/// its real tokens. The model computes over padding too: twenty 100-token
/// texts in one call with a 500-token text run over 10,500 positions for
/// 2,500 real tokens, and recall embeds a window of mostly short records in
/// one batch.
#[cfg(any(feature = "embed", test))]
fn plan_batches(lengths: &[usize], limits: BatchLimits) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|&i| lengths[i]);

    let mut groups = Vec::new();
    let mut group: Vec<usize> = Vec::new();
    let mut real_tokens = 0usize;
    for i in order {
        // Sorted ascending, so this text is the longest the group would hold
        // and sets its padded length.
        let len = lengths[i].max(1);
        let padded = (group.len() + 1).saturating_mul(len);
        let real = real_tokens + len;
        let fits = padded.saturating_mul(len) <= limits.attention
            && padded <= limits.padded_tokens
            && padded.saturating_mul(4) <= real.saturating_mul(5);
        if !group.is_empty() && !fits {
            groups.push(std::mem::take(&mut group));
            real_tokens = 0;
        }
        group.push(i);
        real_tokens += len;
    }
    if !group.is_empty() {
        groups.push(group);
    }
    groups
}

/// L2-normalize a vector in place.
#[cfg(feature = "embed")]
fn l2_normalize(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// Resolve the session-pool size from `AXIL_EMBED_SESSIONS` or fall back to 1.
///
/// Invalid values (zero, negative, non-numeric) silently fall back to the
/// default so a typo in the env doesn't break the embedder on startup.
#[cfg(feature = "embed")]
fn env_pool_size() -> usize {
    std::env::var(EMBED_POOL_ENV)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(1)
}

/// Print the execution-provider banner once per process, and only
/// when `AXIL_VERBOSE=1`. `recall-across` opens N sibling DBs in a
/// single invocation, each spinning up its own embedder — the banner
/// is noisy to agent output and useless on the 2nd+ open.
#[cfg(feature = "embed")]
fn log_execution_provider_once(msg: &str) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    crate::util::log_once_if_verbose(&LOGGED, &format!("[axil-vector] {msg}"));
}

/// Windows only: diagnose the DLL-resolution setup that makes ort fail at
/// init. This build needs onnxruntime.dll ≥ 1.22 (ORT API 22); when no
/// runtime sits next to axil.exe and `ORT_DYLIB_PATH` is unset, the loader
/// can fall back to `C:\Windows\System32\onnxruntime.dll` — a 1.10-era DLL
/// that ships with Windows itself — and ort *panics* at init ("The given
/// version [22] is not supported").
///
/// IMPORTANT: this is a *diagnostic*, not a gate. Whether init actually
/// fails depends on how this ort build locates its runtime (a fresh source
/// build can load the build-script's downloaded copy just fine with none of
/// the above satisfied — pre-failing on the heuristic broke exactly that
/// case in CI). Callers must attempt the real init and only consult this to
/// enrich a genuine failure; `axil doctor` reports it as advisory state.
#[cfg(all(feature = "embed", target_os = "windows"))]
pub fn preflight_ort_dll() -> Result<(), String> {
    if std::env::var_os("ORT_DYLIB_PATH").is_some() {
        return Ok(());
    }
    let exe_dir_has_dll = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("onnxruntime.dll").is_file()))
        .unwrap_or(false);
    if exe_dir_has_dll {
        return Ok(()); // app-dir DLL wins the loader search — correct setup
    }
    let sys32 = std::env::var_os("SystemRoot").map(|r| {
        std::path::PathBuf::from(r)
            .join("System32")
            .join("onnxruntime.dll")
    });
    if let Some(p) = sys32.filter(|p| p.is_file()) {
        return Err(format!(
            "no onnxruntime.dll next to the axil binary — Windows would load {} instead, \
             which is the OS-bundled ORT 1.10 and too old for this build (needs >= 1.22), \
             causing a crash at startup. Fix: place a matching onnxruntime.dll next to \
             axil.exe — release archives bundle one, `cargo binstall axildb` sets this up, \
             and source builds can copy target\\release\\onnxruntime.dll. See \
             docs/src/getting-started/installation.md#windows--onnx",
            p.display()
        ));
    }
    Ok(())
}

/// Build one ONNX session for `model_file`. Tries each compile-time-
/// enabled GPU execution provider in priority order (CUDA → DirectML),
/// falling back to CPU on the first one that registers. `log_ep` is the
/// banner-flush switch — only the first call in a multi-session pool
/// emits the "using X EP" line so we don't spam the agent's stderr.
#[cfg(feature = "embed")]
fn build_session(
    model_file: &std::path::Path,
    log_ep: bool,
) -> Result<ort::session::Session, String> {
    // The first ort call in the process runs ORT's global init, which
    // *panics* (not errors) when the resolved onnxruntime.dll is too old.
    // Attempt it under catch_unwind and translate a panic into an error —
    // enriched with the DLL-resolution diagnosis when it applies. Do NOT
    // pre-fail on the diagnosis alone: a fresh source build can init fine
    // via ort's own downloaded runtime with no app-dir DLL at all.
    #[cfg(target_os = "windows")]
    {
        let first_touch = std::panic::catch_unwind(|| ort::session::Session::builder());
        match first_touch {
            Ok(r) => {
                r.map_err(|e| format!("ONNX session builder error: {e}"))?;
            }
            Err(p) => {
                let panic_msg = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown panic".to_string());
                let hint = preflight_ort_dll()
                    .err()
                    .map(|d| format!(" Likely cause: {d}"))
                    .unwrap_or_default();
                return Err(format!(
                    "Failed to initialize ORT API ({panic_msg}).{hint}"
                ));
            }
        }
    }

    fn fresh_builder() -> Result<ort::session::builder::SessionBuilder, String> {
        ort::session::Session::builder()
            .map_err(|e| format!("ONNX session builder error: {e}"))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|e| format!("optimization level error: {e}"))?
            .with_intra_threads(std::thread::available_parallelism().map_or(4, |n| n.get().min(8)))
            .map_err(|e| format!("thread config error: {e}"))
    }

    // Priority list of GPU EP attempts, populated from compile-time features.
    // Each entry is (label, closure that consumes a fresh builder and tries
    // to attach the EP). Returning Ok means the EP attached; Err means try
    // the next entry. Pure CPU is the unconditional final fallback.
    #[allow(unused_mut)]
    let mut attempts: Vec<(
        &'static str,
        Box<
            dyn Fn(
                ort::session::builder::SessionBuilder,
            ) -> Result<ort::session::builder::SessionBuilder, ()>,
        >,
    )> = Vec::new();

    #[cfg(feature = "cuda")]
    attempts.push((
        "CUDA",
        Box::new(|b| {
            // `error_on_failure` makes EP registration fail loudly when the CUDA
            // runtime libs can't load (e.g. cuDNN 9.x missing — ORT 1.22 links
            // `cudnn64_9.dll`). Without it, ORT silently falls back to CPU and
            // the "CUDA execution provider enabled" banner below would lie.
            // On failure we return Err and the loop drops through to the next
            // attempt (DirectML, then CPU).
            let ep = ort::execution_providers::cuda::CUDAExecutionProvider::default()
                .build()
                .error_on_failure();
            b.with_execution_providers([ep]).map_err(|_| ())
        }),
    ));

    #[cfg(feature = "directml")]
    attempts.push((
        "DirectML",
        Box::new(|b| {
            let ep = ort::execution_providers::directml::DirectMLExecutionProvider::default()
                .build()
                .error_on_failure();
            b.with_execution_providers([ep]).map_err(|_| ())
        }),
    ));

    for (label, attach) in &attempts {
        let Ok(builder) = fresh_builder() else {
            continue;
        };
        if let Ok(gpu_builder) = attach(builder) {
            if log_ep {
                crate::diagln!("[axil-vector] {label} execution provider enabled");
            }
            return gpu_builder
                .commit_from_file(model_file)
                .map_err(|e| format!("failed to load model {}: {e}", model_file.display()));
        }
    }

    if log_ep {
        if attempts.is_empty() {
            crate::diagln!("[axil-vector] CPU execution provider (no GPU feature compiled in)");
        } else {
            crate::diagln!("[axil-vector] CPU execution provider (GPU EPs attempted but did not register — check driver/runtime libs)");
        }
    }
    fresh_builder()?
        .commit_from_file(model_file)
        .map_err(|e| format!("failed to load model {}: {e}", model_file.display()))
}

// ── MultiEmbedder ─────────────────────────────────────────────────────

/// Interior state for [`MultiEmbedder`], protected by a single lock.
struct MultiEmbedderInner {
    models: HashMap<String, Embedder>,
    active: String,
}

/// A multi-model embedder that holds multiple ONNX models simultaneously,
/// keyed by name. Supports hot-swapping the active model without restarting.
///
/// Uses a single `RwLock` to avoid TOCTOU races between the active model
/// name and the model map.
pub struct MultiEmbedder {
    inner: RwLock<MultiEmbedderInner>,
}

impl MultiEmbedder {
    /// Create a new MultiEmbedder with an initial model.
    pub fn new(model: EmbeddingModel) -> Result<Self, String> {
        let name = model.name().to_string();
        let embedder = Embedder::new(model)?;
        let mut models = HashMap::new();
        models.insert(name.clone(), embedder);
        Ok(Self {
            inner: RwLock::new(MultiEmbedderInner {
                models,
                active: name,
            }),
        })
    }

    /// Load an additional model by type. Does nothing if already loaded.
    pub fn load_model(&self, model: EmbeddingModel) -> Result<(), String> {
        let name = model.name().to_string();
        let mut inner = self.inner.write();
        if inner.models.contains_key(&name) {
            return Ok(());
        }
        let embedder = Embedder::new(model)?;
        inner.models.insert(name, embedder);
        Ok(())
    }

    /// Load a custom model from a user-provided path.
    pub fn load_custom(&self, name: &str, model: EmbeddingModel) -> Result<(), String> {
        let embedder = Embedder::new(model)?;
        self.inner.write().models.insert(name.to_string(), embedder);
        Ok(())
    }

    /// Switch the active model to a different loaded model.
    /// Returns an error if the model is not loaded.
    pub fn switch_active(&self, name: &str) -> Result<(), String> {
        let mut inner = self.inner.write();
        if !inner.models.contains_key(name) {
            let available: Vec<_> = inner.models.keys().cloned().collect();
            return Err(format!(
                "model '{name}' not loaded. Available: {}",
                available.join(", ")
            ));
        }
        inner.active = name.to_string();
        Ok(())
    }

    /// Get the name of the currently active model.
    pub fn active_model(&self) -> String {
        self.inner.read().active.clone()
    }

    /// List all loaded model names with their dimensions.
    pub fn loaded_models(&self) -> Vec<(String, usize)> {
        self.inner
            .read()
            .models
            .iter()
            .map(|(name, e)| (name.clone(), e.dimensions()))
            .collect()
    }

    /// Embed text using the active model.
    pub fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let inner = self.inner.read();
        let embedder = inner
            .models
            .get(&inner.active)
            .ok_or_else(|| format!("active model '{}' not found", inner.active))?;
        embedder.embed(text)
    }

    /// Embed text using a specific named model (not the active one).
    pub fn embed_with(&self, text: &str, model_name: &str) -> Result<Vec<f32>, String> {
        let inner = self.inner.read();
        let embedder = inner
            .models
            .get(model_name)
            .ok_or_else(|| format!("model '{model_name}' not loaded"))?;
        embedder.embed(text)
    }

    /// Unload a model from memory. Cannot unload the active model.
    pub fn unload(&self, name: &str) -> Result<(), String> {
        let mut inner = self.inner.write();
        if inner.active == name {
            return Err("cannot unload the active model — switch to another first".into());
        }
        if inner.models.remove(name).is_none() {
            return Err(format!("model '{name}' not loaded"));
        }
        Ok(())
    }

    /// Dimensions of the active model.
    pub fn dimensions(&self) -> usize {
        let inner = self.inner.read();
        inner
            .models
            .get(&inner.active)
            .map(|e| e.dimensions())
            .unwrap_or(0)
    }
}

#[cfg(all(test, feature = "embed"))]
mod tests {
    use super::*;
    use crate::vector::models::PoolingStrategy;

    #[test]
    fn a_model_that_fails_to_load_fails_at_the_first_embed() {
        let dir = tempfile::tempdir().unwrap();
        let model_file = dir.path().join("model.onnx");
        std::fs::write(&model_file, b"not an onnx graph").unwrap();
        std::fs::write(dir.path().join("tokenizer.json"), b"{}").unwrap();
        let model = EmbeddingModel::Custom {
            path: model_file,
            dimensions: 4,
            pooling: PoolingStrategy::Mean,
            max_seq_len: 16,
        };
        let embedder =
            Embedder::new_with_pool(model, 1).expect("creating it only checks the files exist");
        let first = embedder.embed("hello").unwrap_err();
        assert_eq!(
            embedder.embed("again").unwrap_err(),
            first,
            "a failed load is reported the same way every time"
        );
    }

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn a_batch_matches_one_text_at_a_time_across_groups() {
        let model = EmbeddingModel::BgeSmall;
        if !crate::vector::download::is_model_available(&model) {
            eprintln!("skipped: {} is not installed", model.name());
            return;
        }
        let embedder = Embedder::new_with_pool(model, 1).unwrap();
        let long = "the connection pool times out under load ".repeat(20);
        let texts = [
            "short",
            long.as_str(),
            "a medium length sentence about recall and hooks",
            "x",
            "store decisions immediately rather than batching them at the end",
            "a medium length sentence about memory and decay",
        ];
        let tokenizer = &embedder.runtime().unwrap().tokenizer;
        let lengths: Vec<usize> = texts
            .iter()
            .map(|t| tokenizer.encode(*t, true).unwrap().get_ids().len())
            .collect();
        // The default limits split these by padding; a budget of one 64-token
        // row splits them by attention memory.
        let tight = BatchLimits {
            attention: 64 * 64,
            padded_tokens: usize::MAX,
        };
        for limits in [BatchLimits::DEFAULT, tight] {
            assert!(plan_batches(&lengths, limits).len() > 1);
            let batched = embedder.embed_batch_within(&texts, limits).unwrap();
            assert_eq!(batched.len(), texts.len());
            for (text, got) in texts.iter().zip(&batched) {
                let alone = embedder.embed(text).unwrap();
                let cos = cosine(&alone, got);
                assert!(
                    cos > 0.9999,
                    "{text:?} came back as a different vector ({cos}) under {limits:?}"
                );
            }
        }
    }

    /// Recall rescores a window of records by each one's best chunk cosine to
    /// the query. Embedding every record's chunks in one batch has to give the
    /// scores that one batch per record gives.
    #[test]
    fn a_recall_window_scores_the_same_in_one_batch_as_one_per_record() {
        let model = EmbeddingModel::BgeSmall;
        if !crate::vector::download::is_model_available(&model) {
            eprintln!("skipped: {} is not installed", model.name());
            return;
        }
        let embedder = Embedder::new_with_pool(model, 1).unwrap();
        let long = "the pool times out when every worker holds a connection. ".repeat(28);
        let records: Vec<Vec<String>> = vec![
            vec!["Fixed auth timeout bug".into()],
            vec![long[..1200].to_string(), long[900..].to_string()],
            vec!["Decided to store decisions right after they are made.".into()],
            vec!["Decided to keep the hooks quiet while the database is busy.".into()],
            vec!["hooks".into()],
            vec![
                "Recall rescores the top twenty candidates by chunk similarity, \
                 blending the best chunk cosine into the fused score."
                    .into(),
            ],
            vec![long[..600].to_string()],
        ];
        let query = embedder
            .embed_query("why does the connection pool time out")
            .unwrap();
        let best = |vectors: &[Vec<f32>]| {
            vectors
                .iter()
                .map(|v| cosine(&query, v))
                .fold(0.0f32, f32::max)
        };

        let all: Vec<&str> = records.iter().flatten().map(String::as_str).collect();
        let tokenizer = &embedder.runtime().unwrap().tokenizer;
        let lengths: Vec<usize> = all
            .iter()
            .map(|t| tokenizer.encode(*t, true).unwrap().get_ids().len())
            .collect();
        let padded_call = plan_batches(&lengths, BatchLimits::DEFAULT)
            .into_iter()
            .any(|g| g.iter().any(|&i| lengths[i] != lengths[g[0]]));
        assert!(padded_call, "some call pads one record's text to another's");

        let batched = embedder.embed_batch_impl(&all).unwrap();
        let mut offset = 0;
        for chunks in &records {
            let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
            let per_record = best(&embedder.embed_batch_impl(&refs).unwrap());
            let in_window = best(&batched[offset..offset + chunks.len()]);
            offset += chunks.len();
            assert!(
                (per_record - in_window).abs() < 1e-5,
                "{:?}: {per_record} per record vs {in_window} in one batch",
                chunks[0]
            );
        }
    }
}

/// Batch planning is pure arithmetic over token lengths, so these run without
/// the `embed` feature or a model.
#[cfg(test)]
mod batch_plan_tests {
    use super::{plan_batches, BatchLimits};

    const LIMITS: BatchLimits = BatchLimits::FOR_GPU;

    fn padded(lengths: &[usize], group: &[usize]) -> usize {
        group.len() * group.iter().map(|&i| lengths[i]).max().unwrap()
    }

    fn real(lengths: &[usize], group: &[usize]) -> usize {
        group.iter().map(|&i| lengths[i]).sum()
    }

    fn assert_partition(groups: &[Vec<usize>], n: usize) {
        let mut all: Vec<usize> = groups.iter().flatten().copied().collect();
        all.sort_unstable();
        assert_eq!(all, (0..n).collect::<Vec<_>>(), "every text in one call");
    }

    #[test]
    fn short_texts_are_not_padded_to_a_long_one() {
        // A recall window: mostly short records and one long one. All twenty
        // fit in one call by both caps (20 × 400 ≤ 16 × 512 padded tokens,
        // 20 × 400² ≤ 16 × 512² attention), so only padding splits them.
        let mut lengths = vec![12, 30, 400, 18, 9, 25, 60, 80, 45, 14];
        lengths.extend([20, 22, 35, 70, 90, 110, 16, 28, 40, 55]);
        let groups = plan_batches(&lengths, LIMITS);
        assert_partition(&groups, lengths.len());
        let long = groups.iter().find(|g| g.contains(&2)).unwrap();
        assert_eq!(long, &vec![2], "the long text runs on its own");
        for g in &groups {
            assert!(
                padded(&lengths, g) * 4 <= real(&lengths, g) * 5,
                "{g:?} pads more than a quarter over its real tokens"
            );
        }
    }

    #[test]
    fn texts_of_one_length_share_a_call_up_to_the_padded_token_cap() {
        // 40 × 300 tokens is under the attention cap (40 × 300² ≤ 16 × 512²)
        // and pads nothing, but runs over more positions than the cap allows.
        let lengths = vec![300; 40];
        let groups = plan_batches(&lengths, LIMITS);
        assert_partition(&groups, lengths.len());
        assert_eq!(groups.len(), 2);
        for g in &groups {
            assert!(padded(&lengths, g) <= 16 * 512);
        }
    }

    #[test]
    fn a_text_over_the_budget_runs_alone() {
        // 8,192 tokens (nomic, bge-m3) is over the attention cap on its own.
        let lengths = vec![8192, 20, 8192, 24, 22];
        let groups = plan_batches(&lengths, LIMITS);
        assert_partition(&groups, lengths.len());
        for long in [0, 2] {
            let g = groups.iter().find(|g| g.contains(&long)).unwrap();
            assert_eq!(g, &vec![long]);
        }
        assert!(
            groups.iter().any(|g| g.len() == 3),
            "the short ones share one"
        );
    }

    #[test]
    fn the_attention_cap_splits_long_texts_of_one_length() {
        // 20 × 1,024² is over the attention cap; the padded-token cap alone
        // would allow 8 of them per call, the attention cap 4.
        let lengths = vec![1024; 20];
        let groups = plan_batches(&lengths, LIMITS);
        assert_partition(&groups, lengths.len());
        assert!(groups.iter().all(|g| g.len() == 4));
    }

    #[test]
    fn a_processor_gets_few_long_texts_at_once() {
        for (length, texts) in [(512, 1), (256, 4), (128, 16), (32, 64)] {
            let groups = plan_batches(&vec![length; 128], BatchLimits::FOR_CPU);
            assert_partition(&groups, 128);
            assert!(groups.iter().all(|g| g.len() == texts), "{length} tokens");
        }
    }

    #[test]
    fn no_texts_plan_no_calls() {
        assert!(plan_batches(&[], LIMITS).is_empty());
    }
}
