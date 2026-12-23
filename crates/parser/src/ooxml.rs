use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;
use zip::ZipArchive;

use crate::{ParseError, ParseResult};

/// Streaming OOXML text extraction for `.docx`, `.xlsx`, and `.pptx`.
/// Reads XML entries sequentially and stops appending once `max_bytes` is reached to avoid OOM.
pub fn parse_ooxml(path: &Path, ext: &str, max_bytes: usize) -> ParseResult<String> {
    let file = File::open(path)?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| ParseError::Archive(format!("zip open failed: {e}")))?;

    match ext {
        "docx" => extract_matching_entries(&mut archive, &["word/document.xml"], &[b"t"], &[b"p"], max_bytes),
        "xlsx" => {
            let mut names = Vec::new();
            for i in 0..archive.len() {
                if let Some(name) = archive.name_for_index(i) {
                    if name == "xl/sharedStrings.xml"
                        || (name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml"))
                    {
                        names.push(name.to_string());
                    }
                }
            }
            names.sort();
            let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
            extract_matching_entries(&mut archive, &refs, &[b"t", b"v"], &[b"si", b"row"], max_bytes)
        }
        "pptx" => {
            let mut names = Vec::new();
            for i in 0..archive.len() {
                if let Some(name) = archive.name_for_index(i) {
                    if name.starts_with("ppt/slides/slide") && name.ends_with(".xml") {
                        names.push(name.to_string());
                    }
                }
            }
            names.sort();
            let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
            extract_matching_entries(&mut archive, &refs, &[b"t"], &[b"p"], max_bytes)
        }
        other => Err(ParseError::Unsupported(format!("unsupported OOXML extension: {other}"))),
    }
}

fn extract_matching_entries(
    archive: &mut ZipArchive<File>,
    entry_names: &[&str],
    text_tags: &[&[u8]],
    break_tags: &[&[u8]],
    max_bytes: usize,
) -> ParseResult<String> {
    let mut output = String::with_capacity(max_bytes.min(64 * 1024));
    let mut buf = Vec::with_capacity(8192);

    for name in entry_names {
        if output.len() >= max_bytes {
            break;
        }
        let Ok(entry) = archive.by_name(name) else {
            continue;
        };

        let mut reader = Reader::from_reader(BufReader::new(entry));
        reader.config_mut().trim_text(true);
        let mut inside_text_tag = false;

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let local = e.local_name();
                    if text_tags.iter().any(|t| *t == local.as_ref()) {
                        inside_text_tag = true;
                    }
                }
                Ok(Event::End(e)) => {
                    let local = e.local_name();
                    if text_tags.iter().any(|t| *t == local.as_ref()) {
                        inside_text_tag = false;
                    } else if break_tags.iter().any(|t| *t == local.as_ref())
                        && !output.ends_with('\n')
                        && !output.is_empty()
                    {
                        output.push('\n');
                    }
                }
                Ok(Event::Text(e)) => {
                    if inside_text_tag {
                        let text = e
                            .unescape()
                            .map_err(|err| ParseError::Xml(err.to_string()))?;
                        let remaining = max_bytes.saturating_sub(output.len());
                        if remaining == 0 {
                            break;
                        }
                        if text.len() <= remaining {
                            output.push_str(&text);
                        } else {
                            let mut cut = remaining;
                            while cut > 0 && !text.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            output.push_str(&text[..cut]);
                            break;
                        }
                    }
                }
                Ok(Event::Eof) => break,
                Err(err) => return Err(ParseError::Xml(err.to_string())),
                _ => {}
            }
            buf.clear();
        }
    }

    Ok(output)
}
