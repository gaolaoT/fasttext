use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

/// Name under which the CJK + ASCII hybrid tokenizer is registered in Tantivy.
pub const CJK_TOKENIZER_NAME: &str = "fasttext_cjk";

/// Hybrid tokenizer tailored for mixed Chinese / English / code documents:
/// - ASCII alphanumeric runs are lowercased as whole words (with identifier splitting on `_`).
/// - CJK Unified Ideographs are emitted as unigrams and overlapping bigrams so both
///   single-character and multi-character queries match reliably without external dict files.
///
/// For higher-precision dictionary segmentation, users can swap in `tantivy-jieba` behind a
/// feature flag without changing any indexing or query code.
#[derive(Clone, Default)]
pub struct CjkTokenizer;

impl Tokenizer for CjkTokenizer {
    type TokenStream<'a> = CjkTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let mut tokens = Vec::new();
        let mut position = 0usize;

        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let mut i = 0usize;

        while i < chars.len() {
            let (byte_start, ch) = chars[i];

            if is_cjk(ch) {
                let start_i = i;
                while i < chars.len() && is_cjk(chars[i].1) {
                    i += 1;
                }
                let run = &chars[start_i..i];

                // Emit unigrams for single-char recall and bigrams for phrase precision.
                for idx in 0..run.len() {
                    let (u_from, u_ch) = run[idx];
                    let u_to = u_from + u_ch.len_utf8();
                    tokens.push(Token {
                        offset_from: u_from,
                        offset_to: u_to,
                        position,
                        text: text[u_from..u_to].to_string(),
                        position_length: 1,
                    });
                    position += 1;

                    if idx + 1 < run.len() {
                        let (b_from, _) = run[idx];
                        let (b_next, b_next_ch) = run[idx + 1];
                        let b_to = b_next + b_next_ch.len_utf8();
                        tokens.push(Token {
                            offset_from: b_from,
                            offset_to: b_to,
                            position,
                            text: text[b_from..b_to].to_string(),
                            position_length: 1,
                        });
                        position += 1;
                    }
                }
            } else if ch.is_alphanumeric() {
                let mut byte_end = byte_start + ch.len_utf8();
                i += 1;
                while i < chars.len() && chars[i].1.is_alphanumeric() {
                    let (pos, c) = chars[i];
                    byte_end = pos + c.len_utf8();
                    i += 1;
                }
                tokens.push(Token {
                    offset_from: byte_start,
                    offset_to: byte_end,
                    position,
                    text: text[byte_start..byte_end].to_lowercase(),
                    position_length: 1,
                });
                position += 1;
            } else {
                i += 1;
            }
        }

        CjkTokenStream {
            tokens,
            index: 0,
            current: Token::default(),
            _marker: std::marker::PhantomData,
        }
    }
}

pub struct CjkTokenStream<'a> {
    tokens: Vec<Token>,
    index: usize,
    current: Token,
    _marker: std::marker::PhantomData<&'a str>,
}

impl<'a> TokenStream for CjkTokenStream<'a> {
    fn advance(&mut self) -> bool {
        if self.index < self.tokens.len() {
            self.current = self.tokens[self.index].clone();
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.current
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.current
    }
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF   // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x3040..=0x309F // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0xAC00..=0xD7AF // Hangul Syllables
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_mixed_chinese_and_ascii() {
        let mut tok = CjkTokenizer;
        let mut stream = tok.token_stream("全文检索 fasttext_win MVP 2026");
        let mut out = Vec::new();
        while stream.advance() {
            out.push(stream.token().text.clone());
        }
        assert!(out.contains(&"全".to_string()));
        assert!(out.contains(&"全文".to_string()));
        assert!(out.contains(&"检索".to_string()));
        assert!(out.contains(&"fasttext".to_string()));
        assert!(out.contains(&"win".to_string()));
        assert!(out.contains(&"mvp".to_string()));
        assert!(out.contains(&"2026".to_string()));
    }
}
