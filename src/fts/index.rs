use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use tantivy::collector::TopDocs;
use tantivy::directory::error::LockError;
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, Occur, QueryParser, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, Schema, Value, STORED, STRING, TEXT};
use tantivy::snippet::SnippetGenerator;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, TantivyError, Term};

use crate::record::RecordId;
use crate::AxilError;

/// Maximum query length in bytes to prevent resource exhaustion from
/// complex wildcard/regex patterns in tantivy's Lucene-like parser.
const MAX_QUERY_LEN: usize = 512;

/// Maximum text length (in bytes) indexed per field. Longer text is truncated
/// at a UTF-8 boundary to prevent excessive tokenizer memory usage.
const MAX_INDEXED_TEXT_LEN: usize = 65_536;

/// Over-fetch factor when deduplicating multi-field results.
const DEDUP_OVER_FETCH: usize = 5;

/// High-value field names that get a score boost in global search.
/// Matches in these fields are 2x more important than matches in other fields.
const BOOSTED_FIELDS: &[&str] = &["title", "summary", "name", "subject", "heading"];
const BOOST_FACTOR: f32 = 2.0;

/// Result order: highest score first, equal scores by record id, so ties
/// come back in the same order in every process.
fn best_first(a: (&RecordId, f32), b: (&RecordId, f32)) -> std::cmp::Ordering {
    b.1.partial_cmp(&a.1)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| a.0.cmp(b.0))
}

/// One record's best document from a search (see
/// `FtsIndex::best_doc_per_record`).
struct RankedDoc {
    id: RecordId,
    /// Tantivy's BM25 score.
    score: f32,
    /// Whether the document's field is in [`BOOSTED_FIELDS`] and boosting
    /// applies to this search.
    boosted: bool,
    doc: TantivyDocument,
}

impl RankedDoc {
    /// The BM25 score mapped into [0, 1), with the field boost applied.
    fn normalized_score(&self) -> f32 {
        let normalized = self.score / (self.score + 1.0);
        if self.boosted {
            (normalized * BOOST_FACTOR).min(0.999)
        } else {
            normalized
        }
    }
}

/// Schema version marker for migration detection.
/// v2: added field_name. v3: body STORED for snippet generation.
const SCHEMA_VERSION: &str = "3";

/// Memory budget for the tantivy writer, shared by its indexing threads.
const WRITER_HEAP_BYTES: usize = 15_000_000;

/// How long to wait before a failed write is done again, each time.
const WRITE_RETRY_WAITS: [Duration; 4] = [
    Duration::from_millis(10),
    Duration::from_millis(50),
    Duration::from_millis(200),
    Duration::from_millis(1000),
];

#[derive(Default)]
struct WriterSlot {
    /// `None` only after a failure; the next write opens a new one.
    writer: Option<IndexWriter>,
    /// Whether the writer holds texts that wait for [`FtsIndex::commit`].
    has_deferred: bool,
}

/// Low-level full-text search index backed by tantivy.
///
/// Each record field is indexed as a separate tantivy document with:
/// - `id` — the record ID (STRING | STORED, for full-record deletion and dedup)
/// - `doc_key` — `"{id}\0{field_name}"` composite (STRING, for per-field deletion)
/// - `field_name` — the JSON field name (STRING | STORED, for field-scoped search)
/// - `body` — the searchable text content (TEXT, for BM25 search)
pub struct FtsIndex {
    id_field: Field,
    doc_key_field: Field,
    field_name_field: Field,
    body_field: Field,
    index: Index,
    writer: Mutex<WriterSlot>,
    reader: IndexReader,
    /// True if the index was rebuilt during open (schema migration).
    rebuilt: bool,
}

impl FtsIndex {
    /// Whether the index was rebuilt during open (schema migration).
    /// When true, the caller should reindex all records.
    pub fn needs_reindex(&self) -> bool {
        self.rebuilt
    }

    /// Create or open an FTS index at the given directory path.
    pub fn new(path: &Path) -> crate::Result<Self> {
        std::fs::create_dir_all(path).map_err(|e| {
            AxilError::plugin(format!(
                "failed to create FTS directory {}: {e}",
                path.display()
            ))
        })?;

        // Check for schema migration need.
        let version_file = path.join(".schema_version");
        let needs_rebuild = if version_file.exists() {
            let v = std::fs::read_to_string(&version_file).unwrap_or_default();
            v.trim() != SCHEMA_VERSION
        } else {
            // No version file — could be v1 or fresh. If tantivy files exist, rebuild.
            path.join("meta.json").exists()
        };

        if needs_rebuild {
            Self::rebuild_index_dir(path)?;
        }

        let (schema, id_field, doc_key_field, field_name_field, body_field) = Self::build_schema();

        let dir = MmapDirectory::open(path)
            .map_err(|e| AxilError::plugin(format!("failed to open FTS directory: {e}")))?;
        let index = Index::open_or_create(dir, schema)
            .map_err(|e| AxilError::plugin(format!("failed to open/create FTS index: {e}")))?;

        let writer = Self::open_writer(&index)?;

        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|e: TantivyError| {
                AxilError::plugin(format!("failed to create FTS reader: {e}"))
            })?;

        std::fs::write(&version_file, SCHEMA_VERSION).map_err(|e| {
            AxilError::plugin(format!(
                "failed to write FTS schema version file {}: {e}",
                version_file.display()
            ))
        })?;

        Ok(Self {
            id_field,
            doc_key_field,
            field_name_field,
            body_field,
            index,
            writer: Mutex::new(WriterSlot {
                writer: Some(writer),
                has_deferred: false,
            }),
            reader,
            rebuilt: needs_rebuild,
        })
    }

    /// The index's one writer. While another handle holds it, in this process
    /// or another, this fails with [`AxilError::Busy`] as the database's other
    /// stores do, so a caller can wait and open again.
    fn open_writer(index: &Index) -> crate::Result<IndexWriter> {
        index.writer(WRITER_HEAP_BYTES).map_err(|e| match e {
            TantivyError::LockFailure(LockError::LockBusy, _) => AxilError::Busy,
            e => AxilError::plugin(format!("failed to create FTS writer: {e}")),
        })
    }

    /// The writer, for texts that wait for [`Self::commit`].
    fn writer_for_deferred(&self) -> crate::Result<MappedMutexGuard<'_, IndexWriter>> {
        let mut slot = self.writer.lock();
        if slot.writer.is_none() {
            slot.writer = Some(Self::open_writer(&self.index)?);
        }
        slot.has_deferred = true;
        MutexGuard::try_map(slot, |slot| slot.writer.as_mut())
            .map_err(|_| AxilError::plugin("the FTS index has no writer"))
    }

    /// Close `writer` once its merges are through.
    ///
    /// One that is merely dropped gives the lock of the index back while a
    /// merge may still be ending. That merge then writes its list of segments
    /// over that of the next writer and deletes files the next one counts on,
    /// after which the index can't be opened any more.
    fn close_writer(writer: IndexWriter) -> crate::Result<()> {
        writer
            .wait_merging_threads()
            .map_err(|e| AxilError::plugin(format!("failed waiting for FTS merges: {e}")))
    }

    /// Run `fill` on the writer and commit what it wrote, as one step.
    ///
    /// A commit can fail for a moment: Windows denies access to a file of the
    /// index now and then (seen in 3 of 1,333 commits), as when a virus
    /// scanner has it open. The writer then loses most of what it is given
    /// later, without an error, so the step is done again with a new one.
    /// `fill` deletes what it replaces, so doing it twice is doing it once.
    fn write(&self, fill: impl Fn(&mut IndexWriter) -> crate::Result<()>) -> crate::Result<()> {
        let mut slot = self.writer.lock();
        // They can't be done again, so they don't share a commit with `fill`.
        self.commit_deferred(&mut slot)?;
        let mut waits = WRITE_RETRY_WAITS.iter();
        loop {
            let written = match slot
                .writer
                .take()
                .map_or_else(|| Self::open_writer(&self.index), Ok)
            {
                Ok(mut writer) => {
                    let written = fill(&mut writer).and_then(|()| Self::commit_writer(&mut writer));
                    if written.is_ok() {
                        slot.writer = Some(writer);
                    } else {
                        let _ = Self::close_writer(writer);
                    }
                    written
                }
                Err(error) => Err(error),
            };
            match (written, waits.next()) {
                (Ok(()), _) => return self.reload_reader(),
                (Err(_), Some(wait)) => std::thread::sleep(*wait),
                (Err(error), None) => return Err(error),
            }
        }
    }

    fn build_schema() -> (Schema, Field, Field, Field, Field) {
        let mut sb = Schema::builder();
        let id_field = sb.add_text_field("id", STRING | STORED);
        let doc_key_field = sb.add_text_field("doc_key", STRING);
        let field_name_field = sb.add_text_field("field_name", STRING | STORED);
        let body_field = sb.add_text_field("body", TEXT | STORED);
        (
            sb.build(),
            id_field,
            doc_key_field,
            field_name_field,
            body_field,
        )
    }

    fn rebuild_index_dir(path: &Path) -> crate::Result<()> {
        // Atomic rebuild: create new empty dir, rename old → .old, rename new → target,
        // then remove .old. If we crash between renames, .old still has data.
        let old_path = path.with_extension("fts.old");
        let new_path = path.with_extension("fts.new");
        // Clean up any leftover temp dirs from prior crashes.
        let _ = std::fs::remove_dir_all(&new_path);
        let _ = std::fs::remove_dir_all(&old_path);
        std::fs::create_dir_all(&new_path).map_err(|e| {
            AxilError::plugin(format!(
                "FTS rebuild: failed to create temp dir {}: {e}",
                new_path.display()
            ))
        })?;
        // Rename existing → .old (preserves data if crash happens next).
        if path.exists() {
            std::fs::rename(path, &old_path).map_err(|e| {
                AxilError::plugin(format!(
                    "FTS rebuild: failed to rename {}: {e}",
                    path.display()
                ))
            })?;
        }
        // Rename new → target.
        std::fs::rename(&new_path, path).map_err(|e| {
            AxilError::plugin(format!("FTS rebuild: failed to rename new dir: {e}"))
        })?;
        // Clean up old dir (best effort).
        let _ = std::fs::remove_dir_all(&old_path);
        Ok(())
    }

    /// Build the composite doc_key: `"{id}\0{field_name}"`.
    fn doc_key(id: &RecordId, field: &str) -> String {
        format!("{}\0{}", id.as_str(), field)
    }

    /// Index multiple fields for a single record (full replacement).
    pub fn add_document(
        &self,
        id: &RecordId,
        fields: &HashMap<String, String>,
    ) -> crate::Result<()> {
        self.write(|writer| self.put_document(writer, id, fields))
    }

    /// [`Self::add_document`] for many records, with one commit.
    pub fn add_documents(
        &self,
        documents: &[(&RecordId, HashMap<String, String>)],
    ) -> crate::Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        self.write(|writer| {
            for (id, fields) in documents {
                self.put_document(writer, id, fields)?;
            }
            Ok(())
        })
    }

    /// Index multiple fields without committing: [`Self::commit`] does, and
    /// what it can't write is lost. [`Self::add_documents`] writes it again.
    pub fn add_document_deferred(
        &self,
        id: &RecordId,
        fields: &HashMap<String, String>,
    ) -> crate::Result<()> {
        self.put_document(&mut *self.writer_for_deferred()?, id, fields)
    }

    fn put_document(
        &self,
        writer: &mut IndexWriter,
        id: &RecordId,
        fields: &HashMap<String, String>,
    ) -> crate::Result<()> {
        writer.delete_term(Term::from_field_text(self.id_field, id.as_str()));
        for (field, text) in fields {
            self.put_text(writer, id, field, text)?;
        }
        Ok(())
    }

    fn put_text(
        &self,
        writer: &mut IndexWriter,
        id: &RecordId,
        field: &str,
        text: &str,
    ) -> crate::Result<()> {
        let mut doc = TantivyDocument::default();
        doc.add_text(self.id_field, id.as_str());
        doc.add_text(self.doc_key_field, Self::doc_key(id, field));
        doc.add_text(self.field_name_field, field);
        doc.add_text(self.body_field, truncate_utf8(text, MAX_INDEXED_TEXT_LEN));
        writer
            .add_document(doc)
            .map_err(|e| AxilError::plugin(format!("failed to add FTS document: {e}")))?;
        Ok(())
    }

    /// Index a single field for a record (per-field upsert).
    pub fn index_field(&self, id: &RecordId, field: &str, text: &str) -> crate::Result<()> {
        self.index_field_of(field, &[(id, text)])
    }

    /// [`Self::index_field`] for the same field of many records, with one
    /// commit.
    pub fn index_field_of(&self, field: &str, entries: &[(&RecordId, &str)]) -> crate::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.write(|writer| {
            for (id, text) in entries {
                self.replace_text(writer, id, field, text)?;
            }
            Ok(())
        })
    }

    /// Index a single field without committing: see
    /// [`Self::add_document_deferred`]; [`Self::index_field_of`] is safer.
    pub fn index_field_deferred(
        &self,
        id: &RecordId,
        field: &str,
        text: &str,
    ) -> crate::Result<()> {
        self.replace_text(&mut *self.writer_for_deferred()?, id, field, text)
    }

    fn replace_text(
        &self,
        writer: &mut IndexWriter,
        id: &RecordId,
        field: &str,
        text: &str,
    ) -> crate::Result<()> {
        let key = Self::doc_key(id, field);
        writer.delete_term(Term::from_field_text(self.doc_key_field, &key));
        self.put_text(writer, id, field, text)
    }

    /// Remove all indexed documents for a record ID.
    pub fn remove_document(&self, id: &RecordId) -> crate::Result<()> {
        self.remove_documents(std::slice::from_ref(id))
    }

    /// Remove all indexed documents for each of these record IDs, with one
    /// commit.
    pub fn remove_documents(&self, ids: &[RecordId]) -> crate::Result<()> {
        self.write(|writer| {
            for id in ids {
                writer.delete_term(Term::from_field_text(self.id_field, id.as_str()));
            }
            Ok(())
        })
    }

    /// Search all fields, returning deduplicated ranked results.
    pub fn search(&self, query: &str, limit: usize) -> crate::Result<Vec<(RecordId, f32)>> {
        self.search_internal(query, None, limit)
    }

    /// Fuzzy search with Levenshtein distance tolerance.
    pub fn search_fuzzy(
        &self,
        query: &str,
        distance: u8,
        limit: usize,
    ) -> crate::Result<Vec<(RecordId, f32)>> {
        if query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        Self::validate_query(query)?;

        let searcher = self.reader.searcher();
        let mut query_parser = QueryParser::for_index(&self.index, vec![self.body_field]);
        query_parser.set_field_fuzzy(self.body_field, false, distance.min(2), true);
        let parsed = query_parser
            .parse_query(query)
            .map_err(|e| AxilError::InvalidQuery(format!("FTS fuzzy query parse error: {e}")))?;

        let boost_factor = 2;
        let top_docs = self.execute_search(&searcher, &*parsed, limit * boost_factor)?;
        let mut results = self.collect_deduped(&searcher, &top_docs, limit, true)?;
        results.sort_by(|a, b| best_first((&a.0, a.1), (&b.0, b.1)));
        results.truncate(limit);
        Ok(results)
    }

    /// Search within a specific field only.
    pub fn search_in_field(
        &self,
        query: &str,
        field: &str,
        limit: usize,
    ) -> crate::Result<Vec<(RecordId, f32)>> {
        self.search_internal(query, Some(field), limit)
    }

    /// Search and return results with highlighted snippets.
    pub fn search_with_snippets(
        &self,
        query: &str,
        limit: usize,
        max_snippet_chars: usize,
    ) -> crate::Result<Vec<(RecordId, f32, String)>> {
        if query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        Self::validate_query(query)?;

        let searcher = self.reader.searcher();
        let query_parser = QueryParser::for_index(&self.index, vec![self.body_field]);
        let parsed = query_parser
            .parse_query(query)
            .map_err(|e| AxilError::InvalidQuery(format!("FTS query parse error: {e}")))?;

        let mut snippet_gen = SnippetGenerator::create(&searcher, &*parsed, self.body_field)
            .map_err(|e| AxilError::plugin(format!("failed to create snippet generator: {e}")))?;
        snippet_gen.set_max_num_chars(max_snippet_chars);

        let boost_factor = 2;
        let top_docs = self.execute_search(&searcher, &*parsed, limit * boost_factor)?;

        // Field boosting is applied as in search_internal.
        let mut results = Vec::with_capacity(limit);
        for hit in self.best_doc_per_record(&searcher, &top_docs, true)? {
            let snippet = snippet_gen.snippet_from_doc(&hit.doc);
            let score = hit.normalized_score();
            results.push((hit.id, score, snippet.to_html()));
        }
        results.sort_by(|a, b| best_first((&a.0, a.1), (&b.0, b.1)));
        results.truncate(limit);
        Ok(results)
    }

    fn search_internal(
        &self,
        query: &str,
        field_scope: Option<&str>,
        limit: usize,
    ) -> crate::Result<Vec<(RecordId, f32)>> {
        if query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        Self::validate_query(query)?;

        let searcher = self.reader.searcher();
        let query_parser = QueryParser::for_index(&self.index, vec![self.body_field]);
        let body_query = query_parser
            .parse_query(query)
            .map_err(|e| AxilError::InvalidQuery(format!("FTS query parse error: {e}")))?;

        let effective_query: Box<dyn tantivy::query::Query> = if let Some(field) = field_scope {
            let field_term = Term::from_field_text(self.field_name_field, field);
            let field_query = TermQuery::new(field_term, IndexRecordOption::Basic);
            Box::new(BooleanQuery::new(vec![
                (Occur::Must, body_query),
                (Occur::Must, Box::new(field_query)),
            ]))
        } else {
            body_query
        };

        let apply_boost = field_scope.is_none();
        // When boosting, fetch more candidates to ensure boosted-field docs
        // aren't cut off by BM25 ordering before boost is applied.
        let boost_factor = if apply_boost { 2 } else { 1 };
        let top_docs = self.execute_search(&searcher, &*effective_query, limit * boost_factor)?;
        let mut results = self.collect_deduped(&searcher, &top_docs, limit, apply_boost)?;

        if apply_boost {
            results.sort_by(|a, b| best_first((&a.0, a.1), (&b.0, b.1)));
            results.truncate(limit);
        }

        Ok(results)
    }

    // ── Shared helpers ─────────────────────────────────────────────

    fn validate_query(query: &str) -> crate::Result<()> {
        if query.len() > MAX_QUERY_LEN {
            return Err(AxilError::InvalidQuery(format!(
                "FTS query exceeds maximum length of {MAX_QUERY_LEN} bytes"
            )));
        }
        // Case-insensitive check — Tantivy's QueryParser accepts field names
        // in any case (ID:, Id:, id: all work).
        let lower = query.to_ascii_lowercase();
        if lower.contains("id:") || lower.contains("doc_key:") || lower.contains("field_name:") {
            return Err(AxilError::InvalidQuery(
                "FTS queries must not target internal fields".into(),
            ));
        }
        Ok(())
    }

    fn execute_search(
        &self,
        searcher: &tantivy::Searcher,
        query: &dyn tantivy::query::Query,
        limit: usize,
    ) -> crate::Result<Vec<(f32, tantivy::DocAddress)>> {
        let fetch_limit = limit.saturating_mul(DEDUP_OVER_FETCH);
        searcher
            .search(query, &TopDocs::with_limit(fetch_limit))
            .map_err(|e| AxilError::plugin(format!("FTS search failed: {e}")))
    }

    /// Extract a deduplicated RecordId from a tantivy document.
    /// Returns `None` if the record was already seen.
    /// The best-scoring document of each record among `top_docs`, best
    /// first. Tantivy returns equal scores in document-address order, which
    /// a segment merge changes, so ties are settled here: on equal raw
    /// scores a boosted field (when `apply_boost`) comes first, then the
    /// lower record id. Without that, which of a record's fields counted,
    /// and the order of equal-score records, differed between processes.
    fn best_doc_per_record(
        &self,
        searcher: &tantivy::Searcher,
        top_docs: &[(f32, tantivy::DocAddress)],
        apply_boost: bool,
    ) -> crate::Result<Vec<RankedDoc>> {
        let mut docs = Vec::with_capacity(top_docs.len());
        for (score, doc_address) in top_docs {
            let doc: TantivyDocument = searcher
                .doc(*doc_address)
                .map_err(|e| AxilError::plugin(format!("failed to retrieve FTS document: {e}")))?;
            let Some(id) = doc
                .get_first(self.id_field)
                .and_then(|v| Value::as_str(&v).map(str::to_string))
            else {
                continue;
            };
            let id = RecordId::from_string(&id)
                .map_err(|e| AxilError::plugin(format!("invalid record ID in FTS index: {e}")))?;
            let boosted = apply_boost
                && doc
                    .get_first(self.field_name_field)
                    .and_then(|v| Value::as_str(&v).map(|f| BOOSTED_FIELDS.contains(&f)))
                    .unwrap_or(false);
            docs.push(RankedDoc {
                id,
                score: *score,
                boosted,
                doc,
            });
        }
        docs.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.boosted.cmp(&a.boosted))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut seen = std::collections::HashSet::new();
        docs.retain(|d| seen.insert(d.id.clone()));
        Ok(docs)
    }

    fn collect_deduped(
        &self,
        searcher: &tantivy::Searcher,
        top_docs: &[(f32, tantivy::DocAddress)],
        limit: usize,
        apply_boost: bool,
    ) -> crate::Result<Vec<(RecordId, f32)>> {
        let mut results: Vec<(RecordId, f32)> = self
            .best_doc_per_record(searcher, top_docs, apply_boost)?
            .into_iter()
            .map(|hit| {
                let score = hit.normalized_score();
                (hit.id, score)
            })
            .collect();
        // Boosting re-sorts and truncates in the caller; unboosted results
        // are already in their final order.
        if !apply_boost {
            results.truncate(limit);
        }
        Ok(results)
    }

    /// Return all unique record IDs currently in the FTS index.
    pub fn all_indexed_ids(&self) -> crate::Result<Vec<RecordId>> {
        let searcher = self.reader.searcher();
        let mut ids = std::collections::HashSet::new();
        for segment_reader in searcher.segment_readers() {
            if let Ok(inv_index) = segment_reader.inverted_index(self.id_field) {
                let Ok(mut terms) = inv_index.terms().stream() else {
                    continue;
                };
                while terms.advance() {
                    if let Ok(s) = std::str::from_utf8(terms.key()) {
                        ids.insert(
                            RecordId::from_string(s).unwrap_or_else(|_| RecordId(s.to_string())),
                        );
                    }
                }
            }
        }
        Ok(ids.into_iter().collect())
    }

    /// Commit any pending writes to disk. When that fails they are lost, and
    /// the error says so; the index takes new ones.
    pub fn commit(&self) -> crate::Result<()> {
        self.commit_deferred(&mut self.writer.lock())
    }

    fn commit_deferred(&self, slot: &mut WriterSlot) -> crate::Result<()> {
        if !std::mem::take(&mut slot.has_deferred) {
            return Ok(());
        }
        let Some(mut writer) = slot.writer.take() else {
            return Ok(());
        };
        if let Err(error) = Self::commit_writer(&mut writer) {
            let _ = Self::close_writer(writer);
            return Err(error);
        }
        slot.writer = Some(writer);
        self.reload_reader()
    }

    /// Commit pending writes, then wait until no segment merge is running.
    ///
    /// A commit can start merges on tantivy's merge threads, and a merge that
    /// finishes rewrites `meta.json` and deletes the segment files it
    /// replaced. Dropping the writer does not wait for them, so a caller that
    /// copies the index directory once this index is closed calls this first:
    /// otherwise a file it lists can be deleted before it is copied, or the
    /// copied `meta.json` can name segments the copy lacks. Waiting consumes
    /// the writer, so a new one takes its place: now, or with the next write if
    /// another handle has the index at this moment.
    pub fn wait_for_merges(&self) -> crate::Result<()> {
        let mut slot = self.writer.lock();
        self.commit_deferred(&mut slot)?;
        let waited = slot.writer.take().map_or(Ok(()), Self::close_writer);
        slot.writer = Self::open_writer(&self.index).ok();
        waited?;
        // Merges replaced segments; read the index as it now stands.
        self.reload_reader()
    }

    fn commit_writer(writer: &mut IndexWriter) -> crate::Result<()> {
        writer
            .commit()
            .map_err(|e| AxilError::plugin(format!("failed to commit FTS index: {e}")))?;
        Ok(())
    }

    fn reload_reader(&self) -> crate::Result<()> {
        self.reader
            .reload()
            .map_err(|e| AxilError::plugin(format!("failed to reload FTS reader: {e}")))
    }
}

/// Truncate a string to at most `max_bytes`, respecting UTF-8 boundaries.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl Drop for FtsIndex {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.get_mut().writer.take() {
            let _ = Self::close_writer(writer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_index() -> (FtsIndex, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let idx_path = dir.path().join("fts");
        let index = FtsIndex::new(&idx_path).unwrap();
        (index, dir)
    }

    /// A writer that broke in the middle of a run takes nothing more. The
    /// index gets a new one, and what the broken one refused is there.
    #[test]
    fn a_broken_writer_is_replaced_and_loses_nothing() {
        let (index, _dir) = temp_index();
        let ids = [RecordId::new(), RecordId::new(), RecordId::new()];
        index.index_field(&ids[0], "text", "first shelf").unwrap();

        // Only the first writer gets this one, so it is found if that writer
        // is still the one that commits.
        let stray = RecordId::new();
        let broken = std::cell::Cell::new(false);
        index
            .write(|writer| {
                index.replace_text(writer, &ids[1], "text", "second shelf")?;
                if !broken.replace(true) {
                    index.replace_text(writer, &stray, "text", "stray shelf")?;
                    return Err(AxilError::plugin("a file was held open"));
                }
                Ok(())
            })
            .unwrap();
        // No writer at all, as after a failed reopening.
        drop(index.writer.lock().writer.take());
        index
            .index_field_of("text", &[(&ids[2], "third shelf")])
            .unwrap();

        let mut found: Vec<RecordId> = index
            .search("shelf", 10)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        found.sort();
        let mut expected = ids.to_vec();
        expected.sort();
        assert_eq!(found, expected);
    }

    #[test]
    fn a_write_that_keeps_failing_is_reported_and_blocks_no_later_one() {
        let (index, _dir) = temp_index();
        let refused = index.write(|_| Err(AxilError::plugin("no room")));
        assert!(refused.unwrap_err().to_string().contains("no room"));
        let id = RecordId::new();
        index.index_field(&id, "text", "still works").unwrap();
        assert_eq!(index.search("works", 5).unwrap().len(), 1);
    }

    /// Texts that wait for a commit can't be written again, so a later write
    /// must not take them along: if that one failed they would be gone, and
    /// its second try would say that all is well.
    #[test]
    fn deferred_texts_are_committed_before_a_later_write() {
        let (index, _dir) = temp_index();
        let (waiting, later) = (RecordId::new(), RecordId::new());
        index
            .index_field_deferred(&waiting, "text", "waiting shelf")
            .unwrap();
        let broken = std::cell::Cell::new(false);
        index
            .write(|writer| {
                if !broken.replace(true) {
                    return Err(AxilError::plugin("a file was held open"));
                }
                index.replace_text(writer, &later, "text", "later shelf")
            })
            .unwrap();
        assert_eq!(index.search("shelf", 5).unwrap().len(), 2);
    }

    /// Windows refuses to replace a file that another program has open, as a
    /// virus scanner does for a moment. A commit fails then. No text may be
    /// lost, and the index must stay one that can be opened.
    #[cfg(windows)]
    #[test]
    fn a_refused_commit_loses_no_text_and_leaves_the_index_whole() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        const HELD: Duration = Duration::from_millis(40);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fts");
        let index = FtsIndex::new(&path).unwrap();
        // More than the eight segments that start a merge.
        const WRITES: usize = 20;
        for _ in 0..WRITES {
            let list_of_segments = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(SHARE_READ)
                .open(path.join("meta.json"))
                .unwrap();
            let started = std::time::Instant::now();
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    std::thread::sleep(HELD);
                    drop(list_of_segments);
                });
                index
                    .index_field(&RecordId::new(), "text", "shelf")
                    .unwrap();
            });
            assert!(started.elapsed() >= HELD, "no commit was refused");
        }
        assert_eq!(index.search("shelf", 100).unwrap().len(), WRITES);
        drop(index);
        let index = FtsIndex::new(&path).unwrap();
        assert_eq!(index.search("shelf", 100).unwrap().len(), WRITES);
    }

    /// Every per-record write commits, and enough commits start segment
    /// merges in the background. Once `wait_for_merges` returns nothing
    /// changes the directory any more, and the index still takes writes.
    #[test]
    fn wait_for_merges_leaves_the_directory_still() {
        let (index, dir) = temp_index();
        const N: usize = 16;
        for i in 0..N {
            let mut fields = HashMap::new();
            fields.insert("summary".to_string(), format!("mergeterm doc{i}"));
            index.add_document(&RecordId::new(), &fields).unwrap();
        }
        index.wait_for_merges().unwrap();

        let fts = dir.path().join("fts");
        let files = || {
            let mut files: Vec<(std::ffi::OsString, u64)> = std::fs::read_dir(&fts)
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    (e.file_name(), e.metadata().unwrap().len())
                })
                .collect();
            files.sort();
            files
        };
        let before = files();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(files(), before, "a merge changed the index after the wait");
        let segments = index.index.searchable_segment_ids().unwrap().len();
        assert!(segments < N, "{segments} segments: no merge ran");
        assert_eq!(index.search("mergeterm", 2 * N).unwrap().len(), N);

        // The writer the wait consumed was replaced.
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("summary".to_string(), "afterwait".to_string());
        index.add_document(&id, &fields).unwrap();
        assert_eq!(index.search("afterwait", 10).unwrap()[0].0, id);
    }

    #[test]
    fn add_and_search() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert(
            "summary".to_string(),
            "Fixed the authentication timeout bug in login flow".to_string(),
        );
        index.add_document(&id, &fields).unwrap();

        let results = index.search("authentication", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, id);
        assert!(results[0].1 > 0.0);
        assert!(results[0].1 < 1.0);
    }

    #[test]
    fn search_no_results() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("summary".to_string(), "hello world".to_string());
        index.add_document(&id, &fields).unwrap();
        assert!(index.search("nonexistent", 10).unwrap().is_empty());
    }

    #[test]
    fn search_empty_query() {
        let (index, _dir) = temp_index();
        assert!(index.search("", 10).unwrap().is_empty());
    }

    #[test]
    fn search_empty_index() {
        let (index, _dir) = temp_index();
        assert!(index.search("anything", 10).unwrap().is_empty());
    }

    #[test]
    fn remove_document() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("summary".to_string(), "important text to find".to_string());
        index.add_document(&id, &fields).unwrap();
        assert_eq!(index.search("important", 10).unwrap().len(), 1);

        index.remove_document(&id).unwrap();
        assert!(index.search("important", 10).unwrap().is_empty());
    }

    #[test]
    fn multi_field_search() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("title".to_string(), "Rust programming language".to_string());
        fields.insert(
            "body".to_string(),
            "Systems programming with memory safety".to_string(),
        );
        index.add_document(&id, &fields).unwrap();

        assert_eq!(index.search("Rust", 10).unwrap().len(), 1);
        assert_eq!(index.search("memory safety", 10).unwrap().len(), 1);
    }

    #[test]
    fn multiple_documents_ranked() {
        let (index, _dir) = temp_index();

        let id1 = RecordId::new();
        let mut f1 = HashMap::new();
        f1.insert("text".to_string(), "rust rust rust programming".to_string());
        index.add_document(&id1, &f1).unwrap();

        let id2 = RecordId::new();
        let mut f2 = HashMap::new();
        f2.insert("text".to_string(), "rust programming language".to_string());
        index.add_document(&id2, &f2).unwrap();

        let results = index.search("rust", 10).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results[0].1 >= results[1].1);
    }

    #[test]
    fn index_single_field() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        index
            .index_field(&id, "summary", "database indexing performance")
            .unwrap();
        assert_eq!(index.search("indexing", 10).unwrap().len(), 1);
    }

    #[test]
    fn deduplicates_multi_field_hits() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("title".to_string(), "Learn rust today".to_string());
        fields.insert(
            "desc".to_string(),
            "A rust tutorial for beginners".to_string(),
        );
        index.add_document(&id, &fields).unwrap();
        assert_eq!(index.search("rust", 10).unwrap().len(), 1);
    }

    #[test]
    fn index_field_preserves_other_fields() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        index.index_field(&id, "title", "Rust guide").unwrap();
        index.index_field(&id, "body", "memory safety").unwrap();

        assert_eq!(index.search("Rust", 10).unwrap().len(), 1);
        assert_eq!(index.search("memory", 10).unwrap().len(), 1);
    }

    // ── Field-scoped search ────────────────────────────────────────

    #[test]
    fn field_scoped_search_basic() {
        let (index, _dir) = temp_index();
        let id1 = RecordId::new();
        let mut f1 = HashMap::new();
        f1.insert("title".to_string(), "auth timeout fix".to_string());
        f1.insert("notes".to_string(), "deployed to prod".to_string());
        index.add_document(&id1, &f1).unwrap();

        let id2 = RecordId::new();
        let mut f2 = HashMap::new();
        f2.insert("title".to_string(), "login redesign".to_string());
        f2.insert("notes".to_string(), "auth module touched".to_string());
        index.add_document(&id2, &f2).unwrap();

        // "auth" in title → only id1
        let results = index.search_in_field("auth", "title", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, id1);

        // "auth" in notes → only id2
        let results = index.search_in_field("auth", "notes", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, id2);

        // "auth" globally → both
        assert_eq!(index.search("auth", 10).unwrap().len(), 2);
    }

    #[test]
    fn field_scoped_no_match_in_target() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("title".to_string(), "database optimization".to_string());
        fields.insert("body".to_string(), "authentication improved".to_string());
        index.add_document(&id, &fields).unwrap();

        assert!(index
            .search_in_field("authentication", "title", 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn field_scoped_nonexistent_field() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("title".to_string(), "auth guide".to_string());
        index.add_document(&id, &fields).unwrap();

        assert!(index
            .search_in_field("auth", "nonexistent", 10)
            .unwrap()
            .is_empty());
    }

    // ── Phrase queries ─────────────────────────────────────────────

    #[test]
    fn phrase_query_exact_match() {
        let (index, _dir) = temp_index();
        let id1 = RecordId::new();
        let mut f1 = HashMap::new();
        f1.insert(
            "text".to_string(),
            "the quick brown fox jumps over the lazy dog".to_string(),
        );
        index.add_document(&id1, &f1).unwrap();

        let id2 = RecordId::new();
        let mut f2 = HashMap::new();
        f2.insert(
            "text".to_string(),
            "brown and quick are different words".to_string(),
        );
        index.add_document(&id2, &f2).unwrap();

        // Phrase query: exact sequence
        let results = index.search("\"quick brown fox\"", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, id1);
    }

    #[test]
    fn phrase_query_slop() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("text".to_string(), "the quick brown fox".to_string());
        index.add_document(&id, &fields).unwrap();

        // Slop of 1: allows one word gap
        let results = index.search("\"quick fox\"~1", 10).unwrap();
        assert_eq!(results.len(), 1);
    }

    // ── Fuzzy search ───────────────────────────────────────────────

    #[test]
    fn fuzzy_search_with_typo() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert(
            "text".to_string(),
            "authentication timeout error".to_string(),
        );
        index.add_document(&id, &fields).unwrap();

        // Typo: "authenticaton" (missing 'i')
        let results = index.search_fuzzy("authenticaton", 1, 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, id);
    }

    #[test]
    fn fuzzy_search_exact_still_works() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert(
            "text".to_string(),
            "database indexing performance".to_string(),
        );
        index.add_document(&id, &fields).unwrap();

        let results = index.search_fuzzy("database", 1, 10).unwrap();
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn fuzzy_search_too_far_no_match() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("text".to_string(), "authentication".to_string());
        index.add_document(&id, &fields).unwrap();

        // "xxxxx" is too far from "authentication" even with distance 2
        let results = index.search_fuzzy("xxxxx", 2, 10).unwrap();
        assert!(results.is_empty());
    }

    // ── Snippet generation ─────────────────────────────────────────

    #[test]
    fn snippet_highlights_matched_terms() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert(
            "text".to_string(),
            "Fixed the authentication timeout bug in the login flow".to_string(),
        );
        index.add_document(&id, &fields).unwrap();

        let results = index
            .search_with_snippets("authentication", 10, 150)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, id);
        // Snippet should contain <b> tags around matched term
        assert!(
            results[0].2.contains("<b>"),
            "snippet should highlight matched term: {}",
            results[0].2
        );
    }

    #[test]
    fn snippet_empty_for_no_match() {
        let (index, _dir) = temp_index();
        let id = RecordId::new();
        let mut fields = HashMap::new();
        fields.insert("text".to_string(), "hello world".to_string());
        index.add_document(&id, &fields).unwrap();

        let results = index.search_with_snippets("nonexistent", 10, 150).unwrap();
        assert!(results.is_empty());
    }

    // ── Field boosting ─────────────────────────────────────────────

    #[test]
    fn boosted_field_ranks_higher() {
        let (index, _dir) = temp_index();

        // Record 1: "rust" in title (boosted field)
        let id1 = RecordId::new();
        let mut f1 = HashMap::new();
        f1.insert("title".to_string(), "rust programming".to_string());
        index.add_document(&id1, &f1).unwrap();

        // Record 2: "rust" in notes (non-boosted field)
        let id2 = RecordId::new();
        let mut f2 = HashMap::new();
        f2.insert("notes".to_string(), "rust programming".to_string());
        index.add_document(&id2, &f2).unwrap();

        let results = index.search("rust", 10).unwrap();
        assert_eq!(results.len(), 2);
        // Title match should score higher due to boost
        assert_eq!(results[0].0, id1, "title match should rank first");
        assert!(
            results[0].1 > results[1].1,
            "boosted field should have higher score"
        );
    }
}
