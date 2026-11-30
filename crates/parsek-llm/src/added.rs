//! Keeping untrusted text from turning into special tokens.
//!
//! A vocabulary's *added* tokens — control tokens such as `<|im_end|>` and
//! user-defined ones such as Qwen's `<think>` or `<tool_call>` — are matched by
//! llama.cpp's tokenizer on their literal text. Control tokens are only
//! matched when special-token parsing is on, but user-defined tokens are
//! matched even when it is off, so a document quoting `<think>` would become
//! the real reasoning token. [`AddedTokens`] finds every occurrence of an added
//! token's text and yields cut points *inside* each occurrence; tokenizing the
//! pieces separately can then only produce ordinary tokens.
//!
//! Added tokens consisting of a single character cannot be split and are
//! ignored (such text is in practice also an ordinary token).

use std::collections::HashSet;
use std::ops::Range;

use llama_cpp_2::token::LlamaToken;
use llama_cpp_2::token_type::LlamaTokenAttr;
use llama_cpp_2::vocab::LlamaVocab;

/// The texts of a vocabulary's added tokens, indexed for fast scanning.
#[derive(Debug, Default)]
pub(crate) struct AddedTokens {
    texts: HashSet<Box<[u8]>>,
    /// Distinct text lengths in bytes.
    lengths: Vec<usize>,
    /// Whether some text starts with this byte.
    first_bytes: Box<[bool]>,
}

impl AddedTokens {
    /// Collects the control and user-defined tokens of `vocab`.
    pub(crate) fn from_vocab(vocab: &LlamaVocab<'_>) -> Self {
        let texts = (0..vocab.n_tokens()).map(LlamaToken::new).filter_map(|token| {
            let attrs = vocab.attr(token);
            let added = attrs.contains(LlamaTokenAttr::Control)
                || attrs.contains(LlamaTokenAttr::UserDefined);
            added.then(|| vocab.text(token)).flatten().and_then(|text| text.to_str().ok())
        });
        Self::new(texts)
    }

    /// Indexes the given token texts.
    pub(crate) fn new<'a>(texts: impl IntoIterator<Item = &'a str>) -> Self {
        let mut first_bytes = vec![false; 256].into_boxed_slice();
        let mut set = HashSet::new();
        let mut lengths = Vec::new();
        for text in texts {
            if text.chars().nth(1).is_none() {
                continue;
            }
            if let Some(&first) = text.as_bytes().first()
                && let Some(slot) = first_bytes.get_mut(usize::from(first))
            {
                *slot = true;
            }
            if !lengths.contains(&text.len()) {
                lengths.push(text.len());
            }
            set.insert(Box::<[u8]>::from(text.as_bytes()));
        }
        Self { texts: set, lengths, first_bytes }
    }

    /// Byte ranges of every occurrence (overlapping ones included) of an
    /// added token's text in `text`.
    pub(crate) fn occurrences(&self, text: &str) -> Vec<Range<usize>> {
        let bytes = text.as_bytes();
        let mut found = Vec::new();
        for (start, &byte) in bytes.iter().enumerate() {
            if !self.first_bytes.get(usize::from(byte)).copied().unwrap_or(false) {
                continue;
            }
            for &len in &self.lengths {
                if let Some(candidate) = bytes.get(start..start + len)
                    && self.texts.contains(candidate)
                {
                    found.push(start..start + len);
                }
            }
        }
        found
    }

    /// Splits `text` into pieces none of which contains an added token's text.
    ///
    /// Each occurrence is cut after its first character (a char boundary,
    /// because token texts are valid UTF-8 and start with a leading byte).
    /// Returns `text` itself as the only piece when nothing matches.
    pub(crate) fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let mut cuts: Vec<usize> = self
            .occurrences(text)
            .into_iter()
            .map(|range| {
                let first = text[range.start..].chars().next().map_or(1, char::len_utf8);
                range.start + first
            })
            .collect();
        cuts.sort_unstable();
        cuts.dedup();
        let mut pieces = Vec::with_capacity(cuts.len() + 1);
        let mut start = 0;
        for cut in cuts {
            pieces.push(&text[start..cut]);
            start = cut;
        }
        pieces.push(&text[start..]);
        pieces
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    fn tokens() -> AddedTokens {
        AddedTokens::new(["<think>", "</think>", "<|im_end|>", "<|im_start|>", "日本", "x", ""])
    }

    #[test]
    fn plain_text_is_not_split() {
        let added = tokens();
        assert_eq!(added.split("hello <world> | think"), ["hello <world> | think"]);
        assert!(added.occurrences("x x x").is_empty(), "single characters are ignored");
    }

    #[test]
    fn occurrences_are_cut_inside() {
        let added = tokens();
        let text = "a<think>b</think><|im_end|>";
        assert_eq!(added.occurrences(text), [1..8, 9..17, 17..27]);
        let pieces = added.split(text);
        assert_eq!(pieces, ["a<", "think>b<", "/think><", "|im_end|>"]);
        assert_eq!(pieces.concat(), text);
        for piece in pieces {
            assert!(added.occurrences(piece).is_empty(), "{piece}");
        }
    }

    #[test]
    fn overlapping_and_multibyte_occurrences() {
        let added = AddedTokens::new(["<<", "<<<", "日本語", "本語x"]);
        let text = "<<<< 日本語x";
        let pieces = added.split(text);
        assert_eq!(pieces.concat(), text);
        for piece in &pieces {
            assert!(added.occurrences(piece).is_empty(), "{piece}");
        }
        assert!(pieces.iter().all(|p| !p.is_empty()));
    }

    #[test]
    fn empty_index_finds_nothing() {
        assert_eq!(AddedTokens::default().split("<think>"), ["<think>"]);
    }
}
