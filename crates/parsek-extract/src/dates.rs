//! Rewrites the dates printed in a document as ISO `YYYY-MM-DD` in the copy
//! the model reads.
//!
//! The grammar forces date values into `YYYY-MM-DD`. A small model that
//! starts to copy a printed `17.02.2026` is then held to that shape and
//! produces `1702-02-…`. Showing it the date already in the target form
//! removes the conversion it gets wrong.
//!
//! Only what the lenient parser ([`parse_date`]) reads without doubt is
//! rewritten. A document with any date whose day/month order is open
//! (`05/06/2026`) is left alone altogether: guessing would pass the grounding
//! check even when wrong, and a mix of forms leads a model to prefer the
//! rewritten dates (an invoice's due date becomes its issue date). A date
//! that is part of a longer token (`INV-2026.01.15`) is an identifier and
//! stays. Grounding and the other checks keep reading the text as printed.

use std::borrow::Cow;

use crate::value::{Date, ParseError, parse_date};

/// Years outside this range are more likely section or version numbers.
const YEARS: std::ops::RangeInclusive<u16> = 1900..=2199;

/// A page of a document with its dates in ISO form.
#[derive(Debug)]
pub(crate) struct Rewritten<'a> {
    pub(crate) text: Cow<'a, str>,
    /// Whether the page has a date whose day/month order is open.
    pub(crate) ambiguous: bool,
}

/// Returns `text` with every unambiguous, free-standing date in ISO form,
/// and whether it also has ambiguous ones. Line structure is unchanged: a
/// date never spans a line or a column gap.
pub(crate) fn iso_dates(text: &str) -> Rewritten<'_> {
    let mut out = String::new();
    let mut copied = 0;
    let mut ambiguous = false;
    let mut before = [None, None];
    for (at, c) in text.char_indices() {
        if at >= copied && c.is_alphanumeric() && !joined(before[1], before[0]) {
            match date_at(&text[at..]) {
                Some((len, Ok(iso))) => {
                    out.push_str(&text[copied..at]);
                    out.push_str(&iso);
                    copied = at + len;
                }
                Some((_, Err(Ambiguous))) => ambiguous = true,
                None => {}
            }
        }
        before = [before[1], Some(c)];
    }
    let text = if copied == 0 {
        Cow::Borrowed(text)
    } else {
        out.push_str(&text[copied..]);
        Cow::Owned(out)
    };
    Rewritten { text, ambiguous }
}

/// Whether a token continues across `near`, the character next to a
/// candidate, towards `far`, the one beyond it.
fn joined(near: Option<char>, far: Option<char>) -> bool {
    match near {
        Some(c) if c.is_alphanumeric() => true,
        Some('-' | '/' | '.' | '_') => far.is_some_and(char::is_alphanumeric),
        _ => false,
    }
}

/// A date whose day and month could be either way round.
struct Ambiguous;

/// The date starting at the beginning of `text`: its length in bytes and
/// its ISO form.
fn date_at(text: &str) -> Option<(usize, Result<String, Ambiguous>)> {
    [numeric, day_first, month_first].iter().find_map(|shape| {
        let mut cursor = Cursor { rest: text };
        shape(&mut cursor)?;
        let len = text.len() - cursor.rest.len();
        let mut after = cursor.rest.chars();
        if joined(after.next(), after.next()) {
            return None;
        }
        match parse_date(&text[..len]) {
            Ok(date) => YEARS.contains(&date.year()).then(|| (len, Ok(date.to_string()))),
            Err(ParseError::AmbiguousDate { .. }) => Some((len, Err(Ambiguous))),
            Err(_) => None,
        }
    })
}

/// `31.01.2026`, `2026/01/31`, `31-01-2026`.
fn numeric(cursor: &mut Cursor<'_>) -> Option<()> {
    cursor.digits(1, 4)?;
    let separator = cursor.one_of(&['.', '-', '/'])?;
    cursor.digits(1, 2)?;
    cursor.one_of(&[separator])?;
    cursor.digits(1, 4)
}

/// `31 January 2026`, `31. Januar 2026`, `31st of May 2026`,
/// `31 de enero de 2026`.
fn day_first(cursor: &mut Cursor<'_>) -> Option<()> {
    cursor.digits(1, 2)?;
    if cursor.ordinal().is_none() {
        cursor.one_of(&['.']);
    }
    cursor.gap()?;
    cursor.filler();
    cursor.word()?;
    cursor.one_of(&['.', ',']);
    cursor.gap()?;
    cursor.filler();
    cursor.digits(4, 4)
}

/// `January 31, 2026`, `Jan. 31st 2026`.
fn month_first(cursor: &mut Cursor<'_>) -> Option<()> {
    cursor.word()?;
    cursor.one_of(&['.']);
    cursor.gap()?;
    cursor.digits(1, 2)?;
    cursor.ordinal();
    cursor.one_of(&[',']);
    cursor.gap()?;
    cursor.digits(4, 4)
}

/// A position in the text being matched. A method that fails consumes
/// nothing.
struct Cursor<'a> {
    rest: &'a str,
}

impl Cursor<'_> {
    fn advance(&mut self, len: usize) {
        self.rest = &self.rest[len..];
    }

    /// A whole run of `min..=max` ASCII digits.
    fn digits(&mut self, min: usize, max: usize) -> Option<()> {
        let len = self.rest.bytes().take(max + 1).take_while(u8::is_ascii_digit).count();
        (min..=max).contains(&len).then(|| self.advance(len))
    }

    fn one_of(&mut self, wanted: &[char]) -> Option<char> {
        let c = self.rest.chars().next().filter(|c| wanted.contains(c))?;
        self.advance(c.len_utf8());
        Some(c)
    }

    /// One space; two or more separate table columns.
    fn gap(&mut self) -> Option<()> {
        self.one_of(&[' ', '\u{a0}']).map(|_| ())
    }

    /// A run of letters; the date parser decides whether it names a month.
    fn word(&mut self) -> Option<()> {
        let len = self.rest.find(|c: char| !c.is_alphabetic()).unwrap_or(self.rest.len());
        (len > 0).then(|| self.advance(len))
    }

    fn ordinal(&mut self) -> Option<()> {
        let suffix = self.rest.get(..2)?.to_ascii_lowercase();
        matches!(suffix.as_str(), "st" | "nd" | "rd" | "th").then(|| self.advance(2))
    }

    /// An optional joining word and its space.
    fn filler(&mut self) {
        for word in ["de ", "del ", "of "] {
            if self.rest.starts_with(word) {
                self.advance(word.len());
                return;
            }
        }
    }
}

/// A date found in a line: its byte range and how it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) reading: Reading,
}

/// How a date reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    /// One reading, either because the text leaves no doubt or because only
    /// one of the two readings is a real date.
    Certain(Date),
    /// Day and month are both at most 12 and differ: either order is possible.
    Open { day_first: Date, month_first: Date },
}

/// Every date of `line` with its byte range and reading, in order. It finds
/// the same dates, with the same rules, as [`iso_dates`] rewrites.
pub(crate) fn dates_in(line: &str) -> Vec<Found> {
    let mut found = Vec::new();
    let mut copied = 0;
    let mut before = [None, None];
    for (at, c) in line.char_indices() {
        if at >= copied
            && c.is_alphanumeric()
            && !joined(before[1], before[0])
            && let Some((len, reading)) = reading_at(&line[at..])
        {
            found.push(Found { start: at, end: at + len, reading });
            copied = at + len;
        }
        before = [before[1], Some(c)];
    }
    found
}

/// The date starting at the beginning of `text`: its length in bytes and how
/// it reads. Mirrors [`date_at`], which keeps the same shapes and checks.
fn reading_at(text: &str) -> Option<(usize, Reading)> {
    [numeric, day_first, month_first].iter().find_map(|shape| {
        let mut cursor = Cursor { rest: text };
        shape(&mut cursor)?;
        let len = text.len() - cursor.rest.len();
        let mut after = cursor.rest.chars();
        if joined(after.next(), after.next()) {
            return None;
        }
        let matched = &text[..len];
        match parse_date(matched) {
            Ok(date) => YEARS.contains(&date.year()).then_some((len, Reading::Certain(date))),
            Err(ParseError::AmbiguousDate { .. }) => {
                open_reading(matched).map(|reading| (len, reading))
            }
            Err(_) => None,
        }
    })
}

/// The two readings of an ambiguous date such as `03/04/2026`: day first and
/// month first. A reading that is not a real date is dropped, and the other
/// one then stands as certain.
fn open_reading(text: &str) -> Option<Reading> {
    let sep = text.chars().find(|c| !c.is_ascii_digit())?;
    let parts: Vec<&str> = text.split(sep).collect();
    let [first, second, year] = parts.as_slice() else { return None };
    let first: u8 = first.parse().ok()?;
    let second: u8 = second.parse().ok()?;
    let year: u16 = year.parse().ok()?;
    match (Date::new(year, second, first), Date::new(year, first, second)) {
        (Some(day_first), Some(month_first)) => Some(Reading::Open { day_first, month_first }),
        (Some(date), None) | (None, Some(date)) => Some(Reading::Certain(date)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_unambiguous_dates() {
        for (printed, shown) in [
            ("17.02.2026", "2026-02-17"),
            ("3.3.2026", "2026-03-03"),
            ("2026/01/31", "2026-01-31"),
            ("14/07/2026  12:41", "2026-07-14  12:41"),
            ("01/31/2026", "2026-01-31"),
            ("31-01-2026", "2026-01-31"),
            ("05/05/2026", "2026-05-05"),
            ("3 March 2026", "2026-03-03"),
            ("12 Nov 2026", "2026-11-12"),
            ("31. Januar 2026", "2026-01-31"),
            ("31st of May 2026", "2026-05-31"),
            ("31 de enero de 2026", "2026-01-31"),
            ("21 Ocak 2026", "2026-01-21"),
            ("April 1, 2026", "2026-04-01"),
            ("Jan. 31st 2026", "2026-01-31"),
            ("Date: 17.02.2026.", "Date: 2026-02-17."),
            ("(bis 03.03.2026), netto", "(bis 2026-03-03), netto"),
            ("Tarih:21.10.2026\nVade:20.11.2026", "Tarih:2026-10-21\nVade:2026-11-20"),
            ("01.03.2026 – 31.03.2026", "2026-03-01 – 2026-03-31"),
            ("Šilutė 17.02.2026 €", "Šilutė 2026-02-17 €"),
        ] {
            assert_eq!(iso_dates(printed).text, shown, "{printed}");
        }
    }

    #[test]
    fn keeps_everything_else_as_printed() {
        for text in [
            // Not a date.
            "31.04.2026",
            "13/13/2026",
            "17.02.26",
            "1.1.1000",
            "192.168.10.1",
            "12 items 2026",
            "March 2026",
            "1.234,50",
            // Part of an identifier or a longer token.
            "INV-2026.01.15",
            "2026-01-15-A",
            "RE/17.02.2026",
            "17.02.2026/4",
            "No17.02.2026",
            "117.02.2026",
            "01.03.2026-31.03.2026",
            // Across a column gap or a line.
            "3  March  2026",
            "3 March\n2026",
            "",
        ] {
            let result = iso_dates(text);
            assert!(!result.ambiguous, "{text}");
            assert!(matches!(result.text, Cow::Borrowed(t) if t == text), "{text}");
        }
    }

    #[test]
    fn reports_dates_whose_order_is_open() {
        for text in ["05/06/2026", "09-01-2026", "Date 09-01-2026\nDue 24-01-2026"] {
            assert!(iso_dates(text).ambiguous, "{text}");
        }
        assert!(!iso_dates("05.06.2026 and 05/05/2026").ambiguous);
    }
}
