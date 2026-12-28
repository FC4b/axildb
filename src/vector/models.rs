use std::path::PathBuf;

/// Pooling strategy used to reduce token-level hidden states to a single vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolingStrategy {
    /// Use the [CLS] token's hidden state (position 0). Used by BGE models.
    Cls,
    /// Average all token hidden states, weighted by attention mask. Used by Nomic.
    Mean,
}

/// Supported embedding models.
#[derive(Debug, Clone)]
pub enum EmbeddingModel {
    /// bge-small-en-v1.5: 384 dimensions, ~127 MB ONNX.
    BgeSmall,
    /// bge-small-en-v1.5 (int8 quantized): 384 dimensions, ~32 MB ONNX.
    /// Dynamically quantized export of the same checkpoint, ~4x smaller than
    /// the fp32 one; its quality and speed against fp32 are not benchmarked.
    BgeSmallInt8,
    /// bge-base-en-v1.5: 768 dimensions, ~416 MB ONNX.
    BgeBase,
    /// nomic-embed-text-v1.5: 768 dimensions, ~522 MB ONNX (Matryoshka).
    Nomic,
    /// BAAI/bge-m3: 1024 dimensions, ~2.1 GB ONNX, 8192-token context.
    ///
    /// Multilingual, multi-functionality: supports dense retrieval,
    /// multi-vector retrieval, and sparse retrieval from one checkpoint.
    /// Strongest general-purpose embedder in the BGE family; use it when
    /// retrieval quality matters more than insert throughput and disk.
    /// XLM-RoBERTa backbone; its dense head pools on [CLS].
    BgeM3,
    /// Alibaba-NLP/gte-modernbert-base: 768 dimensions, ~569 MB ONNX, 8192-token context.
    ///
    /// ModernBERT backbone, Apache-2.0, MTEB 64.38 (vs bge-small 62.17).
    /// 16× longer context than bge-small without truncation. [CLS] pooling.
    /// Registered as an additional option; bge-small remains the default.
    /// Switch via `axil.toml` `[database] embedding_model = "gte-modernbert-base"`.
    GteModernbertBase,
    /// ibm-granite/granite-embedding-small-english-r2: 384 dimensions, ~188 MB
    /// ONNX, 8192-token context.
    ///
    /// ModernBERT backbone (47M parameters), Apache-2.0, [CLS] pooling, no
    /// query or document prompt. Same width as bge-small, so only the model a
    /// store records ([`crate::vector::identity`]) tells their stores apart:
    /// switching between them needs a re-embed all the same.
    ///
    /// Experimental; bge-small remains the default. The supersede (0.92) and
    /// conflict-candidate (0.65) cosine thresholds were tuned on bge-small, and
    /// granite's same-table cosines run higher: median 0.80 against 0.66 on
    /// Axil's own project memory
    /// (`benchmarks/results/embedding-model-ab-2026-10-15.json`).
    GraniteSmallR2,
    /// User-provided ONNX model.
    Custom {
        path: PathBuf,
        dimensions: usize,
        pooling: PoolingStrategy,
        max_seq_len: usize,
    },
}

const BEKKO: &str = "bekko-embedding-v1-a25m";

impl EmbeddingModel {
    /// Every model Axil can download, the default first.
    pub fn built_in() -> Vec<Self> {
        vec![
            Self::BgeSmall,
            Self::BgeSmallInt8,
            Self::BgeBase,
            Self::Nomic,
            Self::BgeM3,
            Self::GteModernbertBase,
            Self::GraniteSmallR2,
            Self::bekko(),
        ]
    }

    /// hotchpotch/bekko-embedding-v1-a25m: 384 dimensions, ~190 MB ONNX,
    /// 8192-token context, mean pooling, no prompts, MIT.
    ///
    /// Multilingual, and the model of `axil files`: over 12 languages
    /// (XQuAD) it puts the right passage first for 90% of the questions,
    /// where bge-small-en does for 41%, and for 95% against 92% in English.
    ///
    /// It has no variant of its own, because one more would break every
    /// `match` that names them all. Its name stands where a custom model has
    /// its path, and [`Self::is_custom`] tells the two apart.
    pub(crate) fn bekko() -> Self {
        Self::Custom {
            path: BEKKO.into(),
            dimensions: 384,
            pooling: PoolingStrategy::Mean,
            max_seq_len: 8192,
        }
    }

    /// Whether the user brought this model, so that its files are where they
    /// say and Axil can't download them.
    pub(crate) fn is_custom(&self) -> bool {
        matches!(self, Self::Custom { path, .. } if path.as_os_str() != BEKKO)
    }

    /// Output vector dimensions for this model.
    pub fn dimensions(&self) -> usize {
        match self {
            Self::BgeSmall | Self::BgeSmallInt8 => 384,
            Self::BgeBase => 768,
            Self::Nomic => 768,
            Self::BgeM3 => 1024,
            Self::GteModernbertBase => 768,
            Self::GraniteSmallR2 => 384,
            Self::Custom { dimensions, .. } => *dimensions,
        }
    }

    /// Text put before a search query. Empty for every model.
    /// nomic-embed-text was trained with `search_query: ` / `search_document: `
    /// and they lift its vector-only ranking, but not fused recall: on the
    /// dogfood eval they move 5 answers up and 5 down and drop 2 from the
    /// prompt hook's block, and on LongMemEval they lower NDCG@10 from 0.947
    /// to 0.914 (`benchmarks/results/nomic-prompts-2026-10-03.json`).
    /// A document prompt would also need a store marker, so that stores
    /// written without it keep being searched without it.
    pub fn query_prefix(&self) -> &'static str {
        ""
    }

    /// Text put before stored text. Empty for every model; see
    /// [`EmbeddingModel::query_prefix`].
    pub fn document_prefix(&self) -> &'static str {
        ""
    }

    /// Human-readable model name.
    pub fn name(&self) -> &str {
        match self {
            Self::BgeSmall => "bge-small-en-v1.5",
            Self::BgeSmallInt8 => "bge-small-en-v1.5-int8",
            Self::BgeBase => "bge-base-en-v1.5",
            Self::Nomic => "nomic-embed-text-v1.5",
            Self::BgeM3 => "bge-m3",
            Self::GteModernbertBase => "gte-modernbert-base",
            Self::GraniteSmallR2 => "granite-embedding-small-english-r2",
            Self::Custom { path, .. } => path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("custom"),
        }
    }

    /// The name a vector store records for the model whose vectors it holds
    /// (see [`crate::vector::identity`]). Two models share it only when they are the
    /// same model: each built-in model has its own, bge-small-en-v1.5's int8
    /// export included, and a custom model is named by its ONNX file's path.
    pub fn store_identity(&self) -> String {
        match self {
            Self::Custom { path, .. } if self.is_custom() => format!("custom:{}", path.display()),
            other => other.name().to_string(),
        }
    }

    /// Resolve the model `axil.toml` names: a built-in model's name or alias,
    /// in any case, or a model registered with `axil model-add`.
    pub fn from_config_name(name: &str) -> Option<Self> {
        Self::from_name(name).or_else(|| load_custom_model(name))
    }

    /// Parse a model name string into an EmbeddingModel variant.
    /// Returns None for unrecognized names.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "bge-small" | "bge-small-en-v1.5" => Some(Self::BgeSmall),
            "bge-small-int8" | "bge-small-en-v1.5-int8" => Some(Self::BgeSmallInt8),
            "bge-base" | "bge-base-en-v1.5" => Some(Self::BgeBase),
            "nomic" | "nomic-embed-text-v1.5" => Some(Self::Nomic),
            "bge-m3" | "bgem3" => Some(Self::BgeM3),
            "gte-modernbert" | "gte-modernbert-base" | "modernbert" => {
                Some(Self::GteModernbertBase)
            }
            "granite-small"
            | "granite-small-r2"
            | "granite-small-english-r2"
            | "granite-embedding-small-english-r2" => Some(Self::GraniteSmallR2),
            "bekko" | BEKKO => Some(Self::bekko()),
            _ => None,
        }
    }

    /// Approximate download size, for display: every file the model needs
    /// (ONNX graph, external weights, tokenizer), rounded, with MB = 2^20
    /// bytes as the download progress lines print it. The exact sizes are
    /// the pinned ones in [`crate::vector::download::pinned_model`].
    pub fn approx_size(&self) -> &'static str {
        match self {
            Self::BgeSmall => "~128 MB",
            Self::BgeSmallInt8 => "~33 MB",
            Self::BgeBase => "~416 MB",
            Self::Nomic => "~523 MB",
            Self::BgeM3 => "~2.1 GB",
            Self::GteModernbertBase => "~572 MB",
            Self::GraniteSmallR2 => "~188 MB",
            Self::Custom { .. } if self.is_custom() => "unknown",
            Self::Custom { .. } => "~223 MB",
        }
    }

    /// Maximum input sequence length (in tokens) for this model.
    pub fn max_seq_len(&self) -> usize {
        match self {
            Self::BgeSmall | Self::BgeSmallInt8 | Self::BgeBase => 512,
            Self::Nomic => 8192,
            Self::BgeM3 => 8192,
            Self::GteModernbertBase => 8192,
            Self::GraniteSmallR2 => 8192,
            Self::Custom { max_seq_len, .. } => *max_seq_len,
        }
    }

    /// Pooling strategy for this model.
    pub fn pooling(&self) -> PoolingStrategy {
        match self {
            Self::BgeSmall | Self::BgeSmallInt8 | Self::BgeBase => PoolingStrategy::Cls,
            // BGE-M3 is XLM-RoBERTa-based; Xenova/bge-m3 ONNX exports use the
            // [CLS] token consistent with the reference implementation of
            // FlagEmbedding's dense retrieval head.
            Self::BgeM3 => PoolingStrategy::Cls,
            Self::Nomic => PoolingStrategy::Mean,
            // Both ModernBERT embedders pool on [CLS]: their
            // sentence-transformers configs say so, as do the model cards'
            // transformers examples (`last_hidden_state[:, 0]`).
            Self::GteModernbertBase | Self::GraniteSmallR2 => PoolingStrategy::Cls,
            Self::Custom { pooling, .. } => *pooling,
        }
    }

    /// Whether this model supports Matryoshka Representation Learning.
    pub fn supports_mrl(&self) -> bool {
        matches!(self, Self::Nomic)
    }

    /// Resolve the model directory path.
    ///
    /// For built-in models: `~/.axil/models/<model_name>/`
    /// For custom models: the provided path's parent directory.
    pub fn model_dir(&self) -> Option<PathBuf> {
        match self {
            Self::Custom { path, .. } if self.is_custom() => path.parent().map(|p| p.to_path_buf()),
            Self::BgeSmallInt8 => {
                dirs_or_home().map(|base| base.join("models").join("bge-small-en-v1.5-int8"))
            }
            _ => dirs_or_home().map(|base| base.join("models").join(self.name())),
        }
    }
}

/// Resolve `~/.axil/` base directory.
fn dirs_or_home() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".axil"))
}

/// Platform home directory (Unix: $HOME, Windows: %USERPROFILE%).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

impl std::fmt::Display for EmbeddingModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl std::str::FromStr for EmbeddingModel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "bge-small" | "bge-small-en-v1.5" => Ok(Self::BgeSmall),
            "bge-small-int8" | "bge-small-en-v1.5-int8" => Ok(Self::BgeSmallInt8),
            "bge-base" | "bge-base-en-v1.5" => Ok(Self::BgeBase),
            "nomic" | "nomic-embed-text-v1.5" => Ok(Self::Nomic),
            "bge-m3" | "bgem3" => Ok(Self::BgeM3),
            "gte-modernbert" | "gte-modernbert-base" | "modernbert" => Ok(Self::GteModernbertBase),
            "granite-small"
            | "granite-small-r2"
            | "granite-small-english-r2"
            | "granite-embedding-small-english-r2" => Ok(Self::GraniteSmallR2),
            "bekko" | BEKKO => Ok(Self::bekko()),
            other => {
                // Check the custom model registry.
                if let Some(model) = load_custom_model(other) {
                    return Ok(model);
                }
                Err(format!("unknown model: {other}"))
            }
        }
    }
}

// ── Custom model registry ─────────────────────────────────────────────

/// Path to the custom models registry file.
fn custom_models_path() -> Option<PathBuf> {
    dirs_or_home().map(|base| base.join("custom_models.json"))
}

/// A serializable custom model entry.
#[derive(serde::Serialize, serde::Deserialize)]
struct CustomModelEntry {
    path: String,
    dimensions: usize,
    pooling: String,
    max_seq_len: usize,
}

/// Save a custom model to the persistent registry at `~/.axil/custom_models.json`.
pub fn save_custom_model(
    name: &str,
    path: &std::path::Path,
    dimensions: usize,
    pooling: PoolingStrategy,
    max_seq_len: usize,
) -> Result<(), String> {
    let registry_path =
        custom_models_path().ok_or_else(|| "cannot resolve ~/.axil directory".to_string())?;

    let mut registry: std::collections::HashMap<String, CustomModelEntry> =
        if registry_path.exists() {
            let data = std::fs::read_to_string(&registry_path)
                .map_err(|e| format!("failed to read custom models registry: {e}"))?;
            serde_json::from_str(&data)
                .map_err(|e| format!("failed to parse custom models registry: {e}"))?
        } else {
            std::collections::HashMap::new()
        };

    registry.insert(
        name.to_string(),
        CustomModelEntry {
            path: path.display().to_string(),
            dimensions,
            pooling: match pooling {
                PoolingStrategy::Cls => "cls".to_string(),
                PoolingStrategy::Mean => "mean".to_string(),
            },
            max_seq_len,
        },
    );

    // Ensure ~/.axil/ exists.
    if let Some(parent) = registry_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create ~/.axil: {e}"))?;
    }

    let json = serde_json::to_string_pretty(&registry)
        .map_err(|e| format!("failed to serialize custom models: {e}"))?;
    std::fs::write(&registry_path, json)
        .map_err(|e| format!("failed to write custom models registry: {e}"))?;

    Ok(())
}

/// Load a custom model by name from the persistent registry.
fn load_custom_model(name: &str) -> Option<EmbeddingModel> {
    let registry_path = custom_models_path()?;
    if !registry_path.exists() {
        return None;
    }
    let data = std::fs::read_to_string(&registry_path).ok()?;
    let registry: std::collections::HashMap<String, CustomModelEntry> =
        serde_json::from_str(&data).ok()?;
    let entry = registry.get(name)?;
    let pooling = match entry.pooling.as_str() {
        "mean" => PoolingStrategy::Mean,
        _ => PoolingStrategy::Cls,
    };
    Some(EmbeddingModel::Custom {
        path: PathBuf::from(&entry.path),
        dimensions: entry.dimensions,
        pooling,
        max_seq_len: entry.max_seq_len,
    })
}

/// List all registered custom models.
pub fn list_custom_models() -> Vec<(String, EmbeddingModel)> {
    let Some(registry_path) = custom_models_path() else {
        return Vec::new();
    };
    if !registry_path.exists() {
        return Vec::new();
    }
    let Ok(data) = std::fs::read_to_string(&registry_path) else {
        return Vec::new();
    };
    let Ok(registry) =
        serde_json::from_str::<std::collections::HashMap<String, CustomModelEntry>>(&data)
    else {
        return Vec::new();
    };
    registry
        .into_iter()
        .filter_map(|(name, entry)| {
            let pooling = match entry.pooling.as_str() {
                "mean" => PoolingStrategy::Mean,
                _ => PoolingStrategy::Cls,
            };
            Some((
                name,
                EmbeddingModel::Custom {
                    path: PathBuf::from(entry.path),
                    dimensions: entry.dimensions,
                    pooling,
                    max_seq_len: entry.max_seq_len,
                },
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bge_m3_metadata() {
        let m = EmbeddingModel::BgeM3;
        assert_eq!(m.dimensions(), 1024);
        assert_eq!(m.name(), "bge-m3");
        assert_eq!(m.max_seq_len(), 8192);
        assert_eq!(m.pooling(), PoolingStrategy::Cls);
        assert!(!m.supports_mrl());
    }

    #[test]
    fn bge_m3_parses_from_name() {
        assert!(matches!(
            EmbeddingModel::from_name("bge-m3"),
            Some(EmbeddingModel::BgeM3)
        ));
        assert!(matches!(
            EmbeddingModel::from_name("BGEM3"),
            Some(EmbeddingModel::BgeM3)
        ));
    }

    #[test]
    fn approx_sizes_match_the_pinned_files() {
        for model in &EmbeddingModel::built_in() {
            let total = crate::vector::download::pinned_model(model).unwrap().total_size() as f64;
            let label = model.approx_size();
            let (number, unit) = label.trim_start_matches('~').split_once(' ').unwrap();
            let scale = match unit {
                "MB" => 1024.0 * 1024.0,
                "GB" => 1024.0 * 1024.0 * 1024.0,
                other => panic!("{model}: unit {other}"),
            };
            let shown = number.parse::<f64>().unwrap() * scale;
            assert!(
                (shown - total).abs() / total < 0.05,
                "{model}: {label} for {total} bytes"
            );
        }
    }

    #[test]
    fn from_name_unknown_returns_none() {
        assert!(EmbeddingModel::from_name("not-a-real-model").is_none());
    }

    #[test]
    fn gte_modernbert_metadata() {
        let m = EmbeddingModel::GteModernbertBase;
        assert_eq!(m.dimensions(), 768);
        assert_eq!(m.name(), "gte-modernbert-base");
        assert_eq!(m.max_seq_len(), 8192);
        assert_eq!(m.pooling(), PoolingStrategy::Cls);
        assert!(!m.supports_mrl());
    }

    #[test]
    fn gte_modernbert_parses_from_name() {
        assert!(matches!(
            EmbeddingModel::from_name("gte-modernbert-base"),
            Some(EmbeddingModel::GteModernbertBase)
        ));
        assert!(matches!(
            EmbeddingModel::from_name("MODERNBERT"),
            Some(EmbeddingModel::GteModernbertBase)
        ));
    }

    #[test]
    fn granite_small_r2_metadata() {
        let m = EmbeddingModel::GraniteSmallR2;
        assert_eq!(m.dimensions(), 384);
        assert_eq!(m.name(), "granite-embedding-small-english-r2");
        assert_eq!(m.max_seq_len(), 8192);
        assert_eq!(m.pooling(), PoolingStrategy::Cls);
        assert!(!m.supports_mrl());
        assert_eq!(m.query_prefix(), "");
        assert_eq!(m.document_prefix(), "");
        assert!(m
            .model_dir()
            .is_some_and(|d| d.ends_with("models/granite-embedding-small-english-r2")));
    }

    #[test]
    fn granite_small_r2_parses_from_every_alias() {
        for name in [
            "granite-small",
            "granite-small-r2",
            "granite-small-english-r2",
            "granite-embedding-small-english-r2",
            "Granite-Small",
        ] {
            assert!(
                matches!(
                    EmbeddingModel::from_name(name),
                    Some(EmbeddingModel::GraniteSmallR2)
                ),
                "{name}"
            );
        }
        let parsed: EmbeddingModel = "granite-embedding-small-english-r2".parse().unwrap();
        assert!(matches!(parsed, EmbeddingModel::GraniteSmallR2));
        // The name a store's config records reads back as the same model.
        let named = EmbeddingModel::GraniteSmallR2;
        assert!(matches!(
            EmbeddingModel::from_name(named.name()),
            Some(EmbeddingModel::GraniteSmallR2)
        ));
    }

    #[test]
    fn bekko_metadata() {
        let m = EmbeddingModel::bekko();
        assert!(!m.is_custom());
        assert_eq!(m.approx_size(), "~223 MB");
        // Its files are with those of the other built-in models.
        let bge = EmbeddingModel::BgeSmall.model_dir().unwrap();
        assert_eq!(m.model_dir().unwrap(), bge.with_file_name(m.name()));
        assert_eq!((m.dimensions(), m.max_seq_len()), (384, 8192));
        assert_eq!(m.pooling(), PoolingStrategy::Mean);
        assert_eq!((m.query_prefix(), m.document_prefix()), ("", ""));
        for name in ["bekko", "Bekko", m.name()] {
            let found = EmbeddingModel::from_name(name).unwrap();
            assert_eq!(found.store_identity(), "bekko-embedding-v1-a25m", "{name}");
        }
        let parsed: EmbeddingModel = m.name().parse().unwrap();
        assert_eq!(parsed.store_identity(), m.name());

        // A file of that name is still the user's own.
        let theirs = EmbeddingModel::Custom {
            path: PathBuf::from("/models/bekko-embedding-v1-a25m"),
            dimensions: 384,
            pooling: PoolingStrategy::Mean,
            max_seq_len: 8192,
        };
        assert!(theirs.is_custom());
        assert_ne!(theirs.store_identity(), m.store_identity());
    }

    /// Every built-in model has a store identity of its own, so a store built
    /// by one is never taken for another's: the 384-dimension trio above all.
    #[test]
    fn store_identities_tell_every_model_apart() {
        let models = EmbeddingModel::built_in();
        let identities: std::collections::HashSet<String> =
            models.iter().map(EmbeddingModel::store_identity).collect();
        assert_eq!(identities.len(), models.len(), "{identities:?}");
        for model in models {
            // An identity reads back as its model, so a store's record names
            // a model the config can name too.
            let back = EmbeddingModel::from_name(&model.store_identity()).unwrap();
            assert_eq!(back.store_identity(), model.store_identity());
        }
    }

    #[test]
    fn custom_models_are_identified_by_their_file() {
        let custom = |path: &str| EmbeddingModel::Custom {
            path: PathBuf::from(path),
            dimensions: 384,
            pooling: PoolingStrategy::Cls,
            max_seq_len: 512,
        };
        // Both files are named model.onnx, so `name()` can't tell them apart.
        let a = custom("/models/a/model.onnx");
        let b = custom("/models/b/model.onnx");
        assert_eq!(a.name(), b.name());
        assert_ne!(a.store_identity(), b.store_identity());
        assert_ne!(
            a.store_identity(),
            EmbeddingModel::BgeSmall.store_identity()
        );
    }

    #[test]
    fn config_names_resolve_built_ins_in_any_case() {
        assert!(matches!(
            EmbeddingModel::from_config_name("Granite-Small"),
            Some(EmbeddingModel::GraniteSmallR2)
        ));
        assert!(matches!(
            EmbeddingModel::from_config_name("bge-small-en-v1.5"),
            Some(EmbeddingModel::BgeSmall)
        ));
        assert!(EmbeddingModel::from_config_name("no-such-model-registered-anywhere").is_none());
    }
}
