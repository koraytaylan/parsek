//! Text hygiene: the character- and line-level clean-up applied to
//! everything the extractor emits.
//!
//! The consumer is a language model, so the goal is plain, predictable text:
//! typographic ligatures become ASCII letter pairs (a model reads `office`,
//! not `o\u{FB03}ce`), the many Unicode space characters become U+0020 (so
//! that column gaps are uniform), and characters that carry no meaning for
//! the reader — control codes, U+FFFD replacement characters produced by
//! unmappable glyphs, zero-width marks, private-use symbols — are dropped.
//! Unicode normalisation (NFC) is deliberately not performed: it would need
//! large tables, and PDF producers overwhelmingly emit precomposed letters.

/// Longest run of spaces kept inside a line; longer runs (huge horizontal
/// gaps or deep indentation) are shortened to this many.
pub(crate) const MAX_SPACE_RUN: usize = 40;

/// Appends `c` to `out` after hygiene: ligatures are expanded, Unicode spaces
/// become U+0020 and meaningless characters are dropped.
pub(crate) fn push_clean_char(out: &mut String, c: char) {
    match c {
        '\u{FB00}' => out.push_str("ff"),
        '\u{FB01}' => out.push_str("fi"),
        '\u{FB02}' => out.push_str("fl"),
        '\u{FB03}' => out.push_str("ffi"),
        '\u{FB04}' => out.push_str("ffl"),
        '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
        '\t'
        | '\u{00A0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{202F}'
        | '\u{205F}'
        | '\u{3000}' => out.push(' '),
        // A soft hyphen is only ever drawn at a line break, where it is visible.
        '\u{00AD}' => out.push('-'),
        '\u{FFFD}'
        | '\u{200B}'..='\u{200D}'
        | '\u{2060}'
        | '\u{FEFF}'
        | '\u{E000}'..='\u{F8FF}' => {}
        c if c.is_control() => {}
        c => out.push(c),
    }
}

/// Applies line-level hygiene to a page's text: shortens space runs longer
/// than [`MAX_SPACE_RUN`], strips trailing whitespace, keeps at most one
/// blank line in a row and removes leading and trailing blank lines.
pub(crate) fn tidy_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_blank = false;
    for line in raw.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            pending_blank = !out.is_empty();
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            if pending_blank {
                out.push('\n');
            }
        }
        pending_blank = false;
        let mut spaces = 0usize;
        for c in line.chars() {
            if c == ' ' {
                spaces += 1;
                if spaces <= MAX_SPACE_RUN {
                    out.push(' ');
                }
            } else {
                spaces = 0;
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "tests"
)]
mod tests {
    use super::*;

    fn clean(s: &str) -> String {
        let mut out = String::new();
        for c in s.chars() {
            push_clean_char(&mut out, c);
        }
        out
    }

    #[test]
    fn expands_ligatures() {
        assert_eq!(
            clean("o\u{FB03}ce \u{FB01}le \u{FB02}ow \u{FB00} \u{FB04}"),
            "office file flow ff ffl"
        );
    }

    #[test]
    fn maps_unicode_spaces_and_drops_noise() {
        assert_eq!(clean("a\u{00A0}b\u{2009}c\u{202F}d\u{3000}e\tf"), "a b c d e f");
        assert_eq!(clean("x\u{FFFD}\u{FFFD}y\u{0007}z\u{200B}\u{FEFF}\u{E001}!"), "xyz!");
        assert_eq!(clean("co\u{00AD}"), "co-");
        assert_eq!(clean("Ğüşİı €"), "Ğüşİı €");
    }

    #[test]
    fn tidies_lines() {
        let raw = "\n\n  a   \n\n\n\nb\t \n\n";
        assert_eq!(tidy_lines(raw), "  a\n\nb");
        let wide = format!("x{}y", " ".repeat(100));
        assert_eq!(tidy_lines(&wide), format!("x{}y", " ".repeat(MAX_SPACE_RUN)));
        assert_eq!(tidy_lines(""), "");
        assert_eq!(tidy_lines("   \n  \n"), "");
    }
}
