//! The library of documents that goes with a memory: where it is, and the
//! engines and the model it is made with.

use std::path::Path;
use std::sync::Arc;

use crate::files::Library;
use crate::fts::FtsEngine;
use crate::plugin::TextEmbedder;
use crate::vector::models::EmbeddingModel;
use crate::vector::{download, open_store_for_model, ModelStore};
use crate::{Axil, AxilError, Result};

/// Documents come in all languages, and most models know one.
fn model() -> EmbeddingModel {
    EmbeddingModel::bekko()
}

/// The documents that belong to the memory at `memory`, in a database beside
/// it: `files.axil` beside `memory.axil`.
pub fn document_library(memory: &Path) -> Library {
    let name = match memory.file_stem().and_then(|stem| stem.to_str()) {
        None | Some("memory") => "files.axil".into(),
        Some(other) => format!("{other}-files.axil"),
    };
    Library::new(memory.with_file_name(name), Box::new(open))
}

fn open(path: &Path) -> Result<Axil> {
    let builder = Axil::open(path);
    let builder = match open_store_for_model(path, &model())? {
        // Each question opens the database anew.
        ModelStore::Open(engine) => {
            builder.with_vector_index(Box::new(engine.with_exact_scan_max(usize::MAX)))
        }
        ModelStore::Refused(mismatch) => {
            return Err(AxilError::plugin(mismatch.degraded(path).reason));
        }
    };
    builder
        .with_fts_index(Arc::new(FtsEngine::open(path)?))
        .build()
}

/// The model documents are embedded with. Its files are downloaded if they
/// aren't there; it is loaded with the first text.
pub fn document_embedder() -> Result<Arc<dyn TextEmbedder>> {
    crate::vector::load_embedder(model())
}

/// Whether [`document_embedder`] has to download nothing.
pub fn has_document_model() -> bool {
    cfg!(feature = "embed") && download::is_model_available(&model())
}
