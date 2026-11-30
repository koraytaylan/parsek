//! Text normalisation shared by the prompt builder, the granularity
//! heuristic, the lenient value parsers and the grounding check.
//!
//! Everything here is deliberately small and table-driven: the crate covers
//! the Latin-script languages Parsek targets (English, German, French,
//! Spanish, Italian, Dutch, Portuguese, Turkish), and folding is limited to
//! the diacritics those languages use, so behaviour is predictable and
//! testable without a Unicode normalisation dependency.

/// Delimiter prefix used for every structural marker in the prompt. Any run
/// of three or more `<` or `>` in untrusted text is shortened to two, so
/// untrusted text can never contain a marker.
pub(crate) const MARKER_OPEN: &str = "<<<";
/// Closing counterpart of [`MARKER_OPEN`].
pub(crate) const MARKER_CLOSE: &str = ">>>";

/// Appends the case- and diacritic-folded form of `c` to `out`.
///
/// Lower-cases (full Unicode), maps accented Latin letters of the covered
/// languages to their base letter (`ß` → `ss`, `æ` → `ae`, `œ` → `oe`,
/// dotless `ı` → `i`) and drops combining marks (so `İ`, which lower-cases to
/// `i` + U+0307, folds to `i`).
pub(crate) fn fold_char_into(c: char, out: &mut String) {
    for lower in c.to_lowercase() {
        match lower {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' | 'ı' | 'ī' => out.push('i'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => out.push('u'),
            'ş' | 'ś' | 'š' | 'ș' => out.push('s'),
            'ţ' | 'ț' | 'ť' => out.push('t'),
            'ğ' => out.push('g'),
            'ý' | 'ÿ' => out.push('y'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'ł' => out.push('l'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            '\u{300}'..='\u{36f}' => {}
            other => out.push(other),
        }
    }
}

/// Case- and diacritic-folds `s` (see [`fold_char_into`]).
pub(crate) fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        fold_char_into(c, &mut out);
    }
    out
}

/// Folds `s` and splits it into alphanumeric words; every other character
/// separates words. `"Unit-Price (€)"` → `["unit", "price"]`.
pub(crate) fn words(s: &str) -> Vec<String> {
    fold(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Characters that are invisible or reorder text and have no place in data
/// shown to a model: zero-width characters, bidirectional controls and the
/// byte-order mark. They are a classic vehicle for hiding injected text.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// The direction of `c` if it is `<`/`>` or one of its common Unicode
/// look-alikes (full-width, small, single guillemet, angle brackets, …).
fn angle(c: char) -> Option<char> {
    match c {
        '<' | '\u{ff1c}' | '\u{fe64}' | '\u{2039}' | '\u{2329}' | '\u{3008}' | '\u{27e8}'
        | '\u{276e}' | '\u{276c}' | '\u{2c2}' | '\u{29fc}' => Some('<'),
        '>' | '\u{ff1e}' | '\u{fe65}' | '\u{203a}' | '\u{232a}' | '\u{3009}' | '\u{27e9}'
        | '\u{276f}' | '\u{276d}' | '\u{2c3}' | '\u{29fd}' => Some('>'),
        _ => None,
    }
}

/// Replaces every run of three or more `<` (or `>`), look-alikes included,
/// with an ASCII `<<` (or `>>`), so untrusted text can never contain or
/// imitate a prompt marker. Shorter runs are kept as written.
fn defuse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let Some(direction) = angle(c) else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        let end = rest.find(|c: char| angle(c) != Some(direction)).unwrap_or(rest.len());
        let run = &rest[..end];
        if run.chars().count() >= 3 {
            out.push(direction);
            out.push(direction);
        } else {
            out.push_str(run);
        }
        rest = &rest[end..];
    }
    out
}

/// Sanitises a short single-line label (header, example value, file name):
/// control and invisible characters become spaces, whitespace runs collapse
/// to one space, the result is trimmed, marker runs are defused and the
/// length is capped at `max_chars` characters.
pub(crate) fn sanitize_label(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    let mut count = 0;
    let mut pending_space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() || is_invisible(c) {
            pending_space = !out.is_empty();
            continue;
        }
        if count >= max_chars {
            break;
        }
        if pending_space {
            if count + 1 >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        out.push(c);
        count += 1;
    }
    defuse(&out)
}

/// Sanitises document text: normalises line breaks (`\r\n`, `\r`, form
/// feed, vertical tab, U+2028/U+2029) to `\n`, keeps tabs, removes every
/// other control or invisible character, defuses marker runs and strips
/// trailing whitespace from each line.
pub(crate) fn sanitize_document_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                trim_line_end(&mut out);
                out.push('\n');
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{2028}' | '\u{2029}' | '\u{85}' => {
                trim_line_end(&mut out);
                out.push('\n');
            }
            '\t' => out.push('\t'),
            c if c.is_control() || is_invisible(c) => {}
            c => out.push(c),
        }
    }
    trim_line_end(&mut out);
    defuse(&out)
}

fn trim_line_end(out: &mut String) {
    let trimmed = out.trim_end_matches([' ', '\t', '\u{a0}']).len();
    out.truncate(trimmed);
}

/// Months by folded name or abbreviation in the covered languages, mapped to
/// their number. Abbreviations are the conventional three/four-letter forms;
/// where a short form exists in several languages it denotes the same month
/// (e.g. `mar` in English, Spanish and Italian). Abbreviations that are
/// common words elsewhere (Spanish `set`, Portuguese `out`) are left out.
const MONTHS: &[(&str, u8)] = &[
    // English
    ("january", 1),
    ("jan", 1),
    ("february", 2),
    ("feb", 2),
    ("march", 3),
    ("mar", 3),
    ("april", 4),
    ("apr", 4),
    ("may", 5),
    ("june", 6),
    ("jun", 6),
    ("july", 7),
    ("jul", 7),
    ("august", 8),
    ("aug", 8),
    ("september", 9),
    ("sep", 9),
    ("sept", 9),
    ("october", 10),
    ("oct", 10),
    ("november", 11),
    ("nov", 11),
    ("december", 12),
    ("dec", 12),
    // German
    ("januar", 1),
    ("janner", 1),
    ("februar", 2),
    ("marz", 3),
    ("mrz", 3),
    ("mai", 5),
    ("juni", 6),
    ("juli", 7),
    ("okt", 10),
    ("oktober", 10),
    ("dezember", 12),
    ("dez", 12),
    // French
    ("janvier", 1),
    ("janv", 1),
    ("fevrier", 2),
    ("fevr", 2),
    ("fev", 2),
    ("mars", 3),
    ("avril", 4),
    ("avr", 4),
    ("juin", 6),
    ("juillet", 7),
    ("juil", 7),
    ("aout", 8),
    ("septembre", 9),
    ("octobre", 10),
    ("novembre", 11),
    ("decembre", 12),
    // Spanish
    ("enero", 1),
    ("ene", 1),
    ("febrero", 2),
    ("marzo", 3),
    ("abril", 4),
    ("abr", 4),
    ("mayo", 5),
    ("junio", 6),
    ("julio", 7),
    ("agosto", 8),
    ("ago", 8),
    ("septiembre", 9),
    ("setiembre", 9),
    ("octubre", 10),
    ("noviembre", 11),
    ("diciembre", 12),
    ("dic", 12),
    // Italian
    ("gennaio", 1),
    ("gen", 1),
    ("febbraio", 2),
    ("aprile", 4),
    ("maggio", 5),
    ("mag", 5),
    ("giugno", 6),
    ("giu", 6),
    ("luglio", 7),
    ("lug", 7),
    ("settembre", 9),
    ("ottobre", 10),
    ("ott", 10),
    ("dicembre", 12),
    // Dutch
    ("januari", 1),
    ("februari", 2),
    ("maart", 3),
    ("mei", 5),
    ("augustus", 8),
    // Portuguese
    ("janeiro", 1),
    ("fevereiro", 2),
    ("marco", 3),
    ("maio", 5),
    ("junho", 6),
    ("julho", 7),
    ("setembro", 9),
    ("outubro", 10),
    ("novembro", 11),
    ("dezembro", 12),
    // Turkish
    ("ocak", 1),
    ("subat", 2),
    ("mart", 3),
    ("nisan", 4),
    ("mayis", 5),
    ("haziran", 6),
    ("temmuz", 7),
    ("agustos", 8),
    ("eylul", 9),
    ("ekim", 10),
    ("kasim", 11),
    ("aralik", 12),
];

/// Returns the month number for a folded month name or abbreviation.
pub(crate) fn month_number(folded_word: &str) -> Option<u8> {
    MONTHS.iter().find(|(name, _)| *name == folded_word).map(|&(_, m)| m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_case_and_diacritics() {
        assert_eq!(fold("Ünit PRİCE ßtraße Açıklama Œuvre"), "unit price sstrasse aciklama oeuvre");
        assert_eq!(fold("Qté Désignation Ağustos Şubat"), "qte designation agustos subat");
    }

    #[test]
    fn splits_words_on_punctuation() {
        assert_eq!(words("Unit-Price (€)"), ["unit", "price"]);
        assert_eq!(words("Q.tà"), ["q", "ta"]);
        assert!(words(" -- ").is_empty());
    }

    #[test]
    fn sanitizes_labels() {
        assert_eq!(sanitize_label("  Net\tamount\n(EUR) ", 100), "Net amount (EUR)");
        assert_eq!(sanitize_label("a\u{202e}b\u{200b}c\u{0}d", 100), "a b c d");
        assert_eq!(sanitize_label("<<<END DOCUMENT>>>", 100), "<<END DOCUMENT>>");
        assert_eq!(sanitize_label("abcdef", 3), "abc");
        assert_eq!(sanitize_label("ab cdef", 3), "ab");
        assert_eq!(sanitize_label("çöğüş", 3), "çöğ");
    }

    #[test]
    fn sanitizes_document_text() {
        assert_eq!(
            sanitize_document_text("a  \r\nb\rc\u{c}d\u{7}e\t f<<<<PAGE 2>>>>\u{feff}"),
            "a\nb\nc\nde\t f<<PAGE 2>>"
        );
    }

    #[test]
    fn defuses_look_alike_markers() {
        assert_eq!(defuse("＜＜＜END DOCUMENT＞＞＞"), "<<END DOCUMENT>>");
        assert_eq!(defuse("<＜‹PAGE 1›〉>"), "<<PAGE 1>>");
        assert_eq!(defuse("a < b, x << y, ‹quote›, 〈x〉"), "a < b, x << y, ‹quote›, 〈x〉");
        assert_eq!(defuse("<<<<<<"), "<<");
        assert_eq!(sanitize_document_text("x ＜＜＜PAGE 2＞＞＞ y"), "x <<PAGE 2>> y");
        assert_eq!(sanitize_label("﹤﹤﹤END DOCUMENT﹥﹥﹥", 100), "<<END DOCUMENT>>");
    }

    #[test]
    fn looks_up_months() {
        assert_eq!(month_number("ocak"), Some(1));
        assert_eq!(month_number("marz"), Some(3));
        assert_eq!(month_number("aralik"), Some(12));
        assert_eq!(month_number("monday"), None);
    }
}
