//! Incremental UTF-8 assembly of token pieces.
//!
//! A token's bytes need not end on a character boundary: byte-fallback
//! tokenizers emit multi-byte characters (emoji, CJK, accented letters) as
//! several single-byte tokens. Decoding each piece on its own would produce
//! U+FFFD replacement characters, so the assembler holds back an incomplete
//! trailing sequence (at most three bytes) until the next piece completes it.
//! Only bytes that can never become valid UTF-8 are replaced by U+FFFD.

/// Buffers incomplete UTF-8 sequences between token pieces.
#[derive(Debug, Default)]
pub(crate) struct Utf8Assembler {
    pending: Vec<u8>,
}

impl Utf8Assembler {
    /// Appends `bytes` and writes every complete character to `out`.
    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut String) {
        if self.pending.is_empty() {
            self.decode(bytes, out);
        } else {
            let mut joined = std::mem::take(&mut self.pending);
            joined.extend_from_slice(bytes);
            self.decode(&joined, out);
        }
    }

    fn decode(&mut self, mut bytes: &[u8], out: &mut String) {
        loop {
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    out.push_str(text);
                    return;
                }
                Err(error) => {
                    let (valid, rest) = bytes.split_at(error.valid_up_to());
                    // `valid` was just checked by `from_utf8`.
                    out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match error.error_len() {
                        None => {
                            self.pending.extend_from_slice(rest);
                            return;
                        }
                        Some(invalid) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            bytes = rest.get(invalid..).unwrap_or_default();
                        }
                    }
                }
            }
        }
    }

    /// Ends the stream, discarding an incomplete trailing sequence (e.g. when
    /// generation stopped in the middle of a character).
    ///
    /// Returns the number of discarded bytes.
    pub(crate) fn finish(&mut self) -> usize {
        let discarded = self.pending.len();
        self.pending.clear();
        discarded
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    fn assemble(pieces: &[&[u8]]) -> (Vec<String>, usize) {
        let mut assembler = Utf8Assembler::default();
        let mut text = String::new();
        let mut increments = Vec::new();
        for piece in pieces {
            let start = text.len();
            assembler.push(piece, &mut text);
            increments.push(text[start..].to_owned());
        }
        (increments, assembler.finish())
    }

    #[test]
    fn ascii_passes_through() {
        assert_eq!(assemble(&[b"ab", b"c"]), (vec!["ab".into(), "c".into()], 0));
    }

    #[test]
    fn split_emoji_is_held_back_until_complete() {
        let emoji = "🎉".as_bytes();
        let (increments, discarded) =
            assemble(&[&emoji[..1], &emoji[1..2], &emoji[2..3], &emoji[3..]]);
        assert_eq!(increments, ["", "", "", "🎉"]);
        assert_eq!(discarded, 0);
    }

    #[test]
    fn split_character_followed_by_text_in_same_piece() {
        let s = "ü!".as_bytes();
        let (increments, _) = assemble(&[b"x\xc3", &s[1..]]);
        assert_eq!(increments, ["x", "ü!"]);
    }

    #[test]
    fn invalid_bytes_become_replacement_characters() {
        let (increments, _) = assemble(&[b"a\xffb", b"\x80c"]);
        assert_eq!(increments.concat(), "a\u{fffd}b\u{fffd}c");
    }

    #[test]
    fn incomplete_sequence_interrupted_by_ascii_is_invalid() {
        let (increments, _) = assemble(&[b"\xe6\x97", b"z"]);
        assert_eq!(increments.concat(), "\u{fffd}z");
    }

    #[test]
    fn truncated_tail_is_discarded_on_finish() {
        let (increments, discarded) = assemble(&[b"ok", &"日".as_bytes()[..2]]);
        assert_eq!(increments.concat(), "ok");
        assert_eq!(discarded, 2);
    }

    #[test]
    fn every_byte_split_of_mixed_text_round_trips() {
        let original = "Grüße, 日本語 and 🎉🇹🇷!";
        let pieces: Vec<&[u8]> = original.as_bytes().chunks(1).collect();
        let (increments, discarded) = assemble(&pieces);
        assert_eq!(increments.concat(), original);
        assert!(!increments.concat().contains('\u{fffd}'));
        assert_eq!(discarded, 0);
    }
}
