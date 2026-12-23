use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::query::QueryParser;
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, FAST, STORED, STRING,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::{doc, Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

use crate::error::CoreResult;
use crate::metadata::{FileMeta, MetadataStats, MetadataStore, ParseStatus};
use crate::tokenizer::{CjkTokenizer, CJK_TOKENIZER_NAME};

const DEFAULT_WRITER_HEAP_BYTES: usize = 64 * 1024 * 1024; // 64 MiB

/// Single document payload submitted to the index engine.
#[derive(Debug, Clone)]
pub struct IndexDocument {
    pub path: String,
    pub title: String,
    pub content: String,
    pub size: u64,
    pub mtime: i64,
    pub file_id: Option<String>,
    pub volume_serial: Option<u64>,
    pub last_usn: Option<i64>,
}

/// Single search match returned to CLI / UI layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub path: String,
    pub title: String,
    pub score: f32,
    pub snippet: String,
    pub size: u64,
    pub mtime: i64,
}

/// Combined Tantivy + SQLite statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStats {
    pub index_dir: String,
    pub tantivy_docs: u64,
    pub metadata: MetadataStats,
}

#[derive(Clone)]
struct SchemaFields {
    path: Field,
    title: Field,
    content: Field,
    size: Field,
    mtime: Field,
}

/// Unified full-text search engine combining a Tantivy `mmap` index with a SQLite WAL metadata store.
pub struct SearchEngine {
    index_dir: PathBuf,
    index: Index,
    reader: IndexReader,
    fields: SchemaFields,
    metadata: MetadataStore,
}

impl SearchEngine {
    /// Opens an existing index or creates a new one inside `index_dir`.
    /// Tantivy segments live in `<index_dir>/tantivy` and metadata in `<index_dir>/metadata.db`.
    pub fn open_or_create(index_dir: &Path) -> CoreResult<Self> {
        let tantivy_dir = index_dir.join("tantivy");
        std::fs::create_dir_all(&tantivy_dir)?;

        let (schema, fields) = build_schema();
        let mmap_dir = MmapDirectory::open(&tantivy_dir)?;
        let index = Index::open_or_create(mmap_dir, schema)?;
        index
            .tokenizers()
            .register(CJK_TOKENIZER_NAME, CjkTokenizer);

        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::OnCommitWithDelay)
            .try_into()?;

        let metadata = MetadataStore::open(&index_dir.join("metadata.db"))?;

        Ok(Self {
            index_dir: index_dir.to_path_buf(),
            index,
            reader,
            fields,
            metadata,
        })
    }

    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    pub fn metadata(&self) -> &MetadataStore {
        &self.metadata
    }

    pub fn writer(&self, heap_bytes: Option<usize>) -> CoreResult<IndexWriter> {
        let budget = heap_bytes.unwrap_or(DEFAULT_WRITER_HEAP_BYTES);
        Ok(self.index.writer(budget)?)
    }

    /// Inserts or replaces a document by its canonical `path` and updates metadata.
    /// Caller must invoke `commit()` to make changes atomically visible to readers.
    pub fn upsert_document(&self, writer: &IndexWriter, doc_in: &IndexDocument) -> CoreResult<()> {
        let path_term = Term::from_field_text(self.fields.path, &doc_in.path);
        writer.delete_term(path_term);

        let tantivy_doc = doc!(
            self.fields.path => doc_in.path.as_str(),
            self.fields.title => doc_in.title.as_str(),
            self.fields.content => doc_in.content.as_str(),
            self.fields.size => doc_in.size,
            self.fields.mtime => doc_in.mtime,
        );
        writer.add_document(tantivy_doc)?;

        let hash = blake3::hash(doc_in.content.as_bytes()).to_hex().to_string();
        self.metadata.upsert_file(&FileMeta {
            path: doc_in.path.clone(),
            file_id: doc_in.file_id.clone(),
            volume_serial: doc_in.volume_serial,
            last_usn: doc_in.last_usn,
            size: doc_in.size,
            mtime: doc_in.mtime,
            content_hash: hash,
            parse_status: ParseStatus::Indexed,
            error_msg: None,
            updated_at: Utc::now().timestamp(),
        })?;
        Ok(())
    }

    /// Marks a file as skipped or failed in metadata without adding empty documents to Tantivy.
    pub fn record_non_indexed(
        &self,
        path: &str,
        size: u64,
        mtime: i64,
        status: ParseStatus,
        error_msg: Option<String>,
    ) -> CoreResult<()> {
        self.metadata.upsert_file(&FileMeta {
            path: path.to_string(),
            file_id: None,
            volume_serial: None,
            last_usn: None,
            size,
            mtime,
            content_hash: String::new(),
            parse_status: status,
            error_msg,
            updated_at: Utc::now().timestamp(),
        })
    }

    /// Removes a document from both Tantivy and SQLite metadata.
    pub fn delete_path(&self, writer: &IndexWriter, path: &str) -> CoreResult<()> {
        let path_term = Term::from_field_text(self.fields.path, path);
        writer.delete_term(path_term);
        self.metadata.delete_file(path)?;
        Ok(())
    }

    /// Atomically commits pending writer mutations and reloads the index reader.
    pub fn commit(&self, writer: &mut IndexWriter) -> CoreResult<u64> {
        let opstamp = writer.commit()?;
        self.reader.reload()?;
        Ok(opstamp)
    }

    /// Full-text search returning ranked hits with highlighted HTML-free/compact snippets.
    pub fn search(&self, query_str: &str, limit: usize) -> CoreResult<Vec<SearchHit>> {
        let searcher = self.reader.searcher();
        let query_parser =
            QueryParser::for_index(&self.index, vec![self.fields.title, self.fields.content]);
        let query = query_parser.parse_query(query_str)?;

        let top_docs = searcher.search(&query, &TopDocs::with_limit(limit.max(1)))?;
        let mut snippet_gen = SnippetGenerator::create(&searcher, &*query, self.fields.content)?;
        snippet_gen.set_max_num_chars(180);

        let mut hits = Vec::with_capacity(top_docs.len());
        for (score, doc_address) in top_docs {
            let retrieved: TantivyDocument = searcher.doc(doc_address)?;
            let path = retrieved
                .get_first(self.fields.path)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let title = retrieved
                .get_first(self.fields.title)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let size = retrieved
                .get_first(self.fields.size)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let mtime = retrieved
                .get_first(self.fields.mtime)
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            let snippet = snippet_gen.snippet_from_doc(&retrieved).to_html();

            hits.push(SearchHit {
                path,
                title,
                score,
                snippet,
                size,
                mtime,
            });
        }

        Ok(hits)
    }

    pub fn stats(&self) -> CoreResult<EngineStats> {
        let searcher = self.reader.searcher();
        Ok(EngineStats {
            index_dir: self.index_dir.display().to_string(),
            tantivy_docs: searcher.num_docs(),
            metadata: self.metadata.stats()?,
        })
    }
}

fn build_schema() -> (Schema, SchemaFields) {
    let mut builder = Schema::builder();
    let text_indexing = TextFieldIndexing::default()
        .set_tokenizer(CJK_TOKENIZER_NAME)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    let text_opts = TextOptions::default()
        .set_indexing_options(text_indexing)
        .set_stored();

    let path = builder.add_text_field("path", STRING | STORED);
    let title = builder.add_text_field("title", text_opts.clone());
    let content = builder.add_text_field("content", text_opts);
    let size = builder.add_u64_field("size", FAST | STORED);
    let mtime = builder.add_i64_field("mtime", FAST | STORED);

    let schema = builder.build();
    (
        schema,
        SchemaFields {
            path,
            title,
            content,
            size,
            mtime,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn end_to_end_index_search_and_delete() {
        let dir = tempdir().unwrap();
        let engine = SearchEngine::open_or_create(dir.path()).unwrap();
        let mut writer = engine.writer(Some(16 * 1024 * 1024)).unwrap();

        engine
            .upsert_document(
                &writer,
                &IndexDocument {
                    path: "C:\\notes\\arch.md".to_string(),
                    title: "arch.md".to_string(),
                    content: "AnyTXT 重构方案采用 Rust 与 Tantivy 实现毫秒级全文检索".to_string(),
                    size: 64,
                    mtime: 100,
                    file_id: None,
                    volume_serial: None,
                    last_usn: None,
                },
            )
            .unwrap();
        engine.commit(&mut writer).unwrap();

        let hits = engine.search("全文检索", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "C:\\notes\\arch.md");
        assert!(!hits[0].snippet.is_empty());

        engine.delete_path(&writer, "C:\\notes\\arch.md").unwrap();
        engine.commit(&mut writer).unwrap();
        assert!(engine.search("全文检索", 5).unwrap().is_empty());
    }
}
