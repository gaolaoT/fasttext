use std::path::Path;

use crate::{ParseError, ParseResult};

/// Pluggable interface for PDF text extraction.
/// In production on Windows, implement this trait using `pdfium-render` or invoke an isolated
/// worker subprocess guarded by `job_object::spawn_sandboxed` so malformed PDFs cannot crash or
/// exhaust host memory.
pub trait PdfExtractor: Send + Sync {
    fn extract_text(&self, path: &Path, max_bytes: usize) -> ParseResult<String>;
}

/// Default MVP extractor placeholder that fails gracefully with `Unsupported` until a concrete
/// PDF backend (`pdfium` / `lopdf` / `pdftotext`) is enabled.
pub struct StubPdfExtractor;

impl PdfExtractor for StubPdfExtractor {
    fn extract_text(&self, path: &Path, _max_bytes: usize) -> ParseResult<String> {
        Err(ParseError::Unsupported(format!(
            "PDF backend not configured for '{}' (plug in pdfium-render or external worker)",
            path.display()
        )))
    }
}
