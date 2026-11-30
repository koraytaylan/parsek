//! Grounding check: is each extracted value actually printed in the
//! document? A cheap guard against misreads and hallucinations.
//!
//! The document is indexed once ([`Evidence::new`], linear in its length);
//! each value is then checked in (amortised) constant time.
//!
//! * **Numbers** match when the document contains the same absolute value
//!   under any common formatting: `1234.5` ⇄ `1234,50`, `1.234,50`,
//!   `1,234.50`, `1 234,50` (also no-break/thin spaces), `1'234.50`,
//!   trailing zeros, leading zeros. Signs are ignored, so a negative amount
//!   is supported by its printed absolute value whether the document shows
//!   `-`, a trailing minus or parentheses. A separator followed by exactly
//!   three digits is read both ways (`1.234` supports 1.234 and 1234).
//! * **Dates** match when the document contains the day, the month (as a
//!   number or a month name/abbreviation in the covered languages) and the
//!   year (four or two digits) as distinct tokens at most two tokens away
//!   from the day (joining words such as `de` or `of` do not count): `31.01.2026`, `2026-01-31`, `31 Jan 26`,
//!   `January 31, 2026`, `31 Ocak 2026`.
//! * **Text** is checked only when it is identifier-like — at most 64
//!   characters and either containing a digit or being a single word — and
//!   matches case-, accent- and whitespace-insensitively as a substring.
//!   Longer free text (names, descriptions) is not checked, nor are columns
//!   recognised as a description, category, direction, payment status or
//!   payment method, whose values are summarised or classified rather than
//!   copied. A value equal to
//!   the file name (or its stem) is supported, and a real ISO 4217 code is
//!   additionally supported by its symbol or conventional word (`EUR` by
//!   `€`, `TRY` by `TL`), since the prompt converts those to codes.
//!
//! Limits: matching is evidence of presence, not of correct assignment — a
//! number that also appears elsewhere (a quantity equal to a price, a total
//! equal to a VAT amount) passes, and a date whose day and month were
//! swapped passes when both numbers are ≤ 12. Values the rules allow to be
//! converted (a currency symbol to an ISO code) are covered; computed values
//! are not, by design, because the prompt forbids computing.

use std::collections::{HashMap, HashSet};

use crate::concept::{Concept, concept};
use crate::currency::{evidence_for, is_iso_code};
use crate::output::Validator;
use crate::text::{fold, fold_char_into, month_number};
use crate::value::{Date, MAX_INTEGER_DIGITS, Value, canonical};
use crate::{Record, error::Warning, error::WarningKind};

/// Window, in tokens, around the day within which month and year must lie.
const DATE_WINDOW: usize = 2;
/// Words that join date parts (`31 de enero de 2026`, `31st of January`);
/// they do not count as tokens for the date window.
const DATE_FILLERS: &[&str] = &["de", "del", "of", "the", "st", "nd", "rd", "th"];
/// Longest text value checked, in characters.
const MAX_CHECKED_TEXT: usize = 64;
/// Most space-separated digit groups joined into one number
/// (`1 234 567,89` has three).
const MAX_JOINED_GROUPS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Atom {
    Number { value: u32, digits: u8 },
    Month(u8),
    Word,
}

/// Index of everything in the document a value can be checked against.
#[derive(Debug)]
pub(crate) struct Evidence {
    /// Canonical absolute values of every number reading.
    numbers: HashSet<String>,
    /// Token sequence for date proximity checks.
    atoms: Vec<Atom>,
    /// Positions in `atoms` of numbers 1–31 written with one or two digits.
    days: HashMap<u8, Vec<usize>>,
    /// Folded document text without whitespace.
    folded: String,
    /// Folded words of the document.
    words: HashSet<String>,
    /// Folded file name and stem, without whitespace.
    file_names: [String; 2],
    /// Latest four-digit year 1990–2100 in the document.
    latest_year: Option<u16>,
}

impl Evidence {
    /// Indexes `pages` and the file `name`.
    pub(crate) fn new<S: AsRef<str>>(pages: &[S], name: &str) -> Self {
        let mut evidence = Self {
            numbers: HashSet::new(),
            atoms: Vec::new(),
            days: HashMap::new(),
            folded: String::new(),
            words: HashSet::new(),
            file_names: [
                squash(name),
                squash(name.rsplit_once('.').map_or(name, |(stem, _)| stem)),
            ],
            latest_year: None,
        };
        for page in pages {
            let page = page.as_ref();
            evidence.index_numbers(page);
            evidence.index_tokens(page);
            for c in page.chars().filter(|c| !c.is_whitespace()) {
                fold_char_into(c, &mut evidence.folded);
            }
        }
        evidence
    }

    /// The latest plausible year printed in the document.
    pub(crate) fn latest_year(&self) -> Option<u16> {
        self.latest_year
    }

    fn index_numbers(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if !chars[i].is_ascii_digit() {
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() {
                let c = chars[i];
                let joins =
                    is_number_separator(c) && chars.get(i + 1).is_some_and(char::is_ascii_digit);
                if c.is_ascii_digit() || joins {
                    i += 1;
                } else {
                    break;
                }
            }
            let run: String = chars[start..i].iter().collect();
            let groups: Vec<&str> = run.split(is_space_separator).collect();
            for first in 0..groups.len() {
                for last in first..groups.len().min(first + MAX_JOINED_GROUPS) {
                    for reading in readings(&groups[first..=last].concat()) {
                        self.numbers.insert(reading);
                    }
                }
            }
        }
    }

    fn index_tokens(&mut self, text: &str) {
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if c.is_ascii_digit() {
                let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
                let digits = &rest[..end];
                rest = &rest[end..];
                let atom = match (u8::try_from(digits.len()), digits.parse::<u32>()) {
                    (Ok(len @ 1..=4), Ok(value)) => Atom::Number { value, digits: len },
                    _ => Atom::Word,
                };
                if let Atom::Number { value, digits } = atom {
                    if digits <= 2
                        && let Ok(day @ 1..=31) = u8::try_from(value)
                    {
                        self.days.entry(day).or_default().push(self.atoms.len());
                    }
                    if digits == 4
                        && let Ok(year @ 1990..=2100) = u16::try_from(value)
                    {
                        self.latest_year = self.latest_year.max(Some(year));
                    }
                }
                self.atoms.push(atom);
            } else if c.is_alphabetic() {
                let end = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
                let word = fold(&rest[..end]);
                rest = &rest[end..];
                if !DATE_FILLERS.contains(&word.as_str()) {
                    self.atoms.push(month_number(&word).map_or(Atom::Word, Atom::Month));
                }
                self.words.insert(word);
            } else {
                rest = &rest[c.len_utf8()..];
            }
        }
    }

    /// `true` when the absolute value of `n` is printed in the document.
    pub(crate) fn supports_number(&self, n: f64) -> bool {
        self.numbers.contains(&canonical(&Value::Number(n.abs())))
    }

    /// `true` when day, month and year of `date` are printed close together.
    pub(crate) fn supports_date(&self, date: Date) -> bool {
        let Some(positions) = self.days.get(&date.day()) else { return false };
        let is_month = |atom: Atom| match atom {
            Atom::Month(m) => m == date.month(),
            Atom::Number { value, digits } => digits <= 2 && value == u32::from(date.month()),
            Atom::Word => false,
        };
        let is_year = |atom: Atom| match atom {
            Atom::Number { value, digits: 4 } => value == u32::from(date.year()),
            Atom::Number { value, digits: 2 } => value == u32::from(date.year() % 100),
            _ => false,
        };
        positions.iter().any(|&day| {
            let window =
                day.saturating_sub(DATE_WINDOW)..(day + DATE_WINDOW + 1).min(self.atoms.len());
            window.clone().any(|month| {
                month != day
                    && is_month(self.atoms[month])
                    && window
                        .clone()
                        .any(|year| year != day && year != month && is_year(self.atoms[year]))
            })
        })
    }

    /// `Some(supported)` for identifier-like text, `None` when the text is
    /// not checked (long or multi-word free text).
    pub(crate) fn supports_text(&self, text: &str) -> Option<bool> {
        let has_digit = text.chars().any(|c| c.is_ascii_digit());
        let single_word = !text.contains(char::is_whitespace);
        if text.chars().count() > MAX_CHECKED_TEXT || !(has_digit || single_word) {
            return None;
        }
        let squashed = squash(text);
        if squashed.is_empty() || self.file_names.contains(&squashed) {
            return Some(true);
        }
        Some(self.folded.contains(&squashed) || self.supports_currency_code(text))
    }

    /// For a real ISO 4217 code in upper case, additional evidence besides
    /// the code itself: its symbol or conventional word (`EUR` by `€`, `TRY`
    /// by `TL`), because the prompt asks for codes where documents print
    /// symbols. Any other text only has the substring rule.
    fn supports_currency_code(&self, text: &str) -> bool {
        if !text.bytes().all(|b| b.is_ascii_uppercase()) || !is_iso_code(text) {
            return false;
        }
        let (symbols, words) = evidence_for(text);
        words.iter().any(|w| self.words.contains(*w))
            || symbols.iter().any(|s| self.folded.contains(s))
    }

    /// Warnings for every non-null number, date and identifier-like text
    /// value that is not supported by the document.
    pub(crate) fn check(&self, records: &[Record], validator: &Validator<'_>) -> Vec<Warning> {
        // Summaries and classifications are written, not copied, so they
        // are not checked even when they look like identifiers.
        let summaries: Vec<bool> = validator
            .schema
            .fields
            .iter()
            .map(|f| concept(&f.name).is_some_and(Concept::is_free_wording))
            .collect();
        let mut warnings = Vec::new();
        for (record, row) in records.iter().enumerate() {
            for (field, value) in row.values.iter().enumerate() {
                let summary = summaries.get(field).copied().unwrap_or(false);
                let shown = match value {
                    Value::Number(n) if !self.supports_number(*n) => canonical(value),
                    Value::Date(d) if !self.supports_date(*d) => canonical(value),
                    Value::Text(t) if !summary && self.supports_text(t) == Some(false) => {
                        format!("“{t}”")
                    }
                    _ => continue,
                };
                warnings.push(Warning {
                    kind: WarningKind::Unsupported,
                    record: Some(record),
                    field: Some(field),
                    message: validator.located(
                        record,
                        field,
                        &format!("{shown} does not appear in the document; please check it."),
                    ),
                });
            }
        }
        warnings
    }
}

fn squash(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        fold_char_into(c, &mut out);
    }
    out
}

fn is_space_separator(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}')
}

fn is_number_separator(c: char) -> bool {
    matches!(c, '.' | ',' | '\'' | '’') || is_space_separator(c)
}

/// Canonical decimal readings of a number token without spaces.
fn readings(token: &str) -> Vec<String> {
    let token: String = token.chars().filter(|&c| c != '\'' && c != '’').collect();
    let dots = token.matches('.').count();
    let commas = token.matches(',').count();
    let mut out = Vec::with_capacity(2);
    let digits_only = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    match (dots, commas) {
        (0, 0) => out.extend(normalise(&token, "")),
        (1, 0) | (0, 1) => {
            let (int, frac) = token.split_once(['.', ',']).unwrap_or((&token, ""));
            out.extend(normalise(int, frac));
            if frac.len() == 3 {
                out.extend(normalise(&format!("{int}{frac}"), ""));
            }
        }
        (_, 0) | (0, _) => out.extend(normalise(&digits_only(&token), "")),
        _ => {
            if let Some(last) = token.rfind(['.', ',']) {
                out.extend(normalise(&digits_only(&token[..last]), &token[last + 1..]));
            }
        }
    }
    out
}

/// `int.frac` without leading zeros in `int` and trailing zeros in `frac`,
/// or `None` when it is not a plausible amount.
fn normalise(int: &str, frac: &str) -> Option<String> {
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    if int.len() > MAX_INTEGER_DIGITS || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out = if int.is_empty() { "0".to_owned() } else { int.to_owned() };
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn evidence(text: &str) -> Evidence {
        Evidence::new(&[text], "Rechnung RE-2026-0042.pdf")
    }

    fn date(y: u16, m: u8, d: u8) -> Date {
        Date::new(y, m, d).unwrap()
    }

    #[test]
    fn numbers_in_many_formats() {
        let cases: &[(&str, f64)] = &[
            ("Total 1234.50", 1234.5),
            ("Summe 1.234,50 €", 1234.5),
            ("Total: $1,234.50", 1234.5),
            ("Montant 1 234,50 €", 1234.5),
            ("Montant 1\u{202f}234,50", 1234.5),
            ("Betrag CHF 1'234.50", 1234.5),
            ("Toplam 1.234,5 TL", 1234.5),
            ("Gutschrift -1.234,50", -1234.5),
            ("Credit (1,234.50)", -1234.5),
            ("Betrag 50,00-", -50.0),
            ("Qty 2 x 10,00", 10.0),
            ("Qty 2 10,00", 2.0),
            ("1.234.567,89", 1_234_567.89),
            ("1,234,567", 1_234_567.0),
            ("Rate 0,1250", 0.125),
            ("KDV %20", 20.0),
            ("1.234", 1.234),
            ("1.234", 1234.0),
            ("Nr 007", 7.0),
            ("0,00", 0.0),
            ("€99", 99.0),
        ];
        for &(text, value) in cases {
            assert!(evidence(text).supports_number(value), "{text} should support {value}");
        }
        let negatives: &[(&str, f64)] = &[
            ("Total 1234.50", 1234.05),
            ("Total 1234.50", 123.45),
            ("Summe 1.234,50", 12.345),
            ("Total 1,234.50", 1.23),
            ("Qty 2 10,00", 12.0),
            ("Ref 2026-0042", 20_260_042.0),
            ("Total 99.99", 100.0),
            ("Nothing", 0.0),
        ];
        for &(text, value) in negatives {
            assert!(!evidence(text).supports_number(value), "{text} should not support {value}");
        }
    }

    #[test]
    fn dates_in_many_formats() {
        let d = date(2026, 1, 31);
        for text in [
            "Datum: 31.01.2026",
            "Date 2026-01-31",
            "31/01/2026",
            "01/31/2026",
            "Invoice date: January 31, 2026",
            "31 Jan 26",
            "31. Januar 2026",
            "Fecha: 31 de enero de 2026",
            "Fatura Tarihi: 31 Ocak 2026",
            "31 janvier 2026",
            "31-gen-2026",
        ] {
            assert!(evidence(text).supports_date(d), "{text}");
        }
        for text in [
            "31.12.2026",
            "30.01.2026",
            "31.01.2025",
            "Invoice 31, item 1, total 2026",
            "31 apples and 1 pear, 7 lines further and in the year 2026 later",
            "",
        ] {
            assert!(!evidence(text).supports_date(d), "{text}");
        }
        assert!(evidence("05.05.2026").supports_date(date(2026, 5, 5)));
        assert!(!evidence("05.2026").supports_date(date(2026, 5, 5)));
    }

    #[test]
    fn text_values() {
        let e = evidence(
            "RECHNUNG Nr. RE-2026-0042\nKunde: K 10023\nGesamt 119,00 €\nÜberweisung an Nordwind",
        );
        assert_eq!(e.supports_text("RE-2026-0042"), Some(true));
        assert_eq!(e.supports_text("re-2026-0042"), Some(true));
        assert_eq!(e.supports_text("K10023"), Some(true));
        assert_eq!(e.supports_text("RE-2026-0043"), Some(false));
        assert_eq!(e.supports_text("nordwind"), Some(true));
        assert_eq!(e.supports_text("Uberweisung"), Some(true));
        assert_eq!(e.supports_text("Südwind"), Some(false));
        assert_eq!(e.supports_text("Nordwind Handels GmbH"), None);
        assert_eq!(e.supports_text(&"x1".repeat(40)), None);
        assert_eq!(e.supports_text("EUR"), Some(true));
        assert_eq!(e.supports_text("USD"), Some(false));
        assert_eq!(e.supports_text("Rechnung RE-2026-0042.pdf"), Some(true));
        assert_eq!(e.supports_text("Rechnung RE-2026-0042"), Some(true));
        let tl = evidence("Toplam 1.000,00 TL");
        assert_eq!(tl.supports_text("TRY"), Some(true));
        assert_eq!(evidence("Title page").supports_text("TRY"), Some(false));
        // Non-currency upper-case words follow the plain substring rule.
        let corp = evidence("Supplier: IBMCorp International");
        assert_eq!(corp.supports_text("IBM"), Some(true));
        assert_eq!(corp.supports_text("IBMC"), Some(true));
        assert_eq!(corp.supports_text("XYZ"), Some(false));
        // Currency codes are supported by the code itself too, like any text.
        assert_eq!(evidence("Amount 5 EUR").supports_text("EUR"), Some(true));
    }

    #[test]
    fn latest_year() {
        assert_eq!(evidence("2019 2026-01-31 1234 2150").latest_year(), Some(2026));
        assert_eq!(evidence("no years").latest_year(), None);
    }

    #[test]
    fn indexing_is_linear_on_big_input() {
        let text = "Pos 1 Widget 1.234,50 31.01.2026\n".repeat(20_000);
        let e = evidence(&text);
        assert!(e.supports_number(1234.5));
        assert!(e.supports_date(date(2026, 1, 31)));
    }
}
