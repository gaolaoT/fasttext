use std::fs::File;
use std::io::Read;
use std::path::Path;

use encoding_rs::{GBK, UTF_16BE, UTF_16LE, UTF_8};

use crate::{ParseError, ParseResult};

/// Reads plain-text or source-code files safely with BOM detection, UTF-8 validation,
/// and a GBK fallback for legacy Windows Chinese text files. Output is capped at `max_bytes`.
pub fn read_text_file(path: &Path, max_bytes: usize) -> ParseResult<String> {
    let file = File::open(path)?;
    let mut raw = Vec::new();
    file.take((max_bytes as u64).saturating_add(4))
        .read_to_end(&mut raw)?;

    // Fast binary guard: reject files with excessive NUL bytes outside UTF-16 BOMs.
    let has_utf16_bom =
        raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF]);
    if !has_utf16_bom && is_likely_binary(&raw) {
        return Err(ParseError::Unsupported("binary content detected".to_string()));
    }

    let decoded = if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let (cow, _, _) = UTF_8.decode(&raw[3..]);
        cow.into_owned()
    } else if raw.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = UTF_16LE.decode(&raw[2..]);
        cow.into_owned()
    } else if raw.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = UTF_16BE.decode(&raw[2..]);
        cow.into_owned()
    } else if let Ok(valid_utf8) = std::str::from_utf8(&raw) {
        valid_utf8.to_string()
    } else {
        // Fallback for legacy GB18030/GBK encoded files common on Chinese Windows systems.
        let (cow, _, had_errors) = GBK.decode(&raw);
        if had_errors {
            let (utf8_lossy, _, _) = UTF_8.decode(&raw);
            utf8_lossy.into_owned()
        } else {
            cow.into_owned()
        }
    };

    Ok(truncate_utf8_bytes(decoded, max_bytes))
}

#[inline]
pub fn truncate_utf8_bytes(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

fn is_likely_binary(sample: &[u8]) -> bool {
    let check_len = sample.len().min(8192);
    if check_len == 0 {
        return false;
    }
    let nul_count = sample[..check_len].iter().filter(|&&b| b == 0).count();
    nul_count * 100 / check_len > 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_on_utf8_char_boundary() {
        let s = "你好世界".to_string(); // 12 bytes
        let t = truncate_utf8_bytes(s, 7);
        assert_eq!(t, "你好");
    }
}
