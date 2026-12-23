pub mod job_object;
pub mod ooxml;
pub mod pdf;
pub mod text;

use std::path::Path;

use thiserror::Error;

pub use job_object::{run_sandboxed_command, WorkerLimits};
pub use pdf::{PdfExtractor, StubPdfExtractor};

/// Maximum extracted text size per document (4 MiB default cap against OOM).
pub const DEFAULT_MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Archive error: {0}")]
    Archive(String),

    #[error("XML parse error: {0}")]
    Xml(String),

    #[error("Sandbox worker error: {0}")]
    Sandbox(String),

    #[error("Unsupported file: {0}")]
    Unsupported(String),
}

pub type ParseResult<T> = Result<T, ParseError>;

/// Unified streaming parser dispatcher.
pub struct DocumentParser {
    max_text_bytes: usize,
    pdf_extractor: Box<dyn PdfExtractor>,
}

impl Default for DocumentParser {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_TEXT_BYTES)
    }
}

impl DocumentParser {
    pub fn new(max_text_bytes: usize) -> Self {
        Self {
            max_text_bytes,
            pdf_extractor: Box::new(StubPdfExtractor),
        }
    }

    pub fn with_pdf_extractor(mut self, extractor: Box<dyn PdfExtractor>) -> Self {
        self.pdf_extractor = extractor;
        self
    }

    /// Parses a file into UTF-8 text based on its lowercase extension.
    pub fn parse_path(&self, path: &Path) -> ParseResult<String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        match ext.as_str() {
            "docx" | "xlsx" | "pptx" => ooxml::parse_ooxml(path, &ext, self.max_text_bytes),
            "pdf" => self.pdf_extractor.extract_text(path, self.max_text_bytes),
            "txt" | "md" | "markdown" | "log" | "csv" | "tsv" | "json" | "yaml" | "yml"
            | "toml" | "xml" | "html" | "htm" | "ini" | "cfg" | "conf" | "rs" | "py" | "js"
            | "ts" | "tsx" | "jsx" | "go" | "java" | "c" | "cc" | "cpp" | "h" | "hpp" | "cs"
            | "sql" | "sh" | "ps1" | "bat" => text::read_text_file(path, self.max_text_bytes),
            "" => Err(ParseError::Unsupported("missing file extension".to_string())),
            other => Err(ParseError::Unsupported(format!("extension '.{other}'"))),
        }
    }
}
