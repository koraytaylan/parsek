//! The values a document offers: every date, number and identifier-like
//! token printed in it, with its position.
//!
//! The reading of a document's text for the values it offers.
//!
//! Dates are found first and hidden from the rest of the line, so a date is
//! never also a number. The other tokens of a line are read as percentages,
//! numbers, identifiers, or nothing. Whether a lone `.` or `,` in an amount
//! is a thousands or a decimal separator is decided by the whole document,
//! since one invoice writes its amounts one way only.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::currency::{iso_code, unambiguous_code};
use crate::dates::{Found, Reading, dates_in};
use crate::value::{Date, plain_decimal};

/// Characters stripped from both ends of a token.
const EDGE: &[char] =
    &['(', ')', '[', ']', '{', '}', '<', '>', ',', ';', ':', '!', '?', '"', '\'', '#'];
/// Currency signs that may stand before or after an amount.
const SIGNS: &[char] = &['$', '€', '£', '₺', '¥'];
/// Spaces that may group the digits of an amount.
const GROUP_SPACES: &[char] = &[' ', '\u{a0}', '\u{202f}', '\u{2009}'];

/// Where a mention starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Position {
    /// Index of the page.
    pub(crate) page: usize,
    /// Index of the line within the page.
    pub(crate) line: usize,
    /// Byte offset within the line.
    pub(crate) start: usize,
}

/// A printed date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DateMention {
    pub(crate) at: Position,
    /// The date; for a date whose day/month order is open, read day first.
    pub(crate) date: Date,
    /// The same text read month first, when the order is open.
    pub(crate) swapped: Option<Date>,
}

/// A printed number.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NumberMention {
    pub(crate) at: Position,
    /// The number as a JSON literal that keeps the printed decimals:
    /// `1.450,00` is `1450.00`, `-187.75` is `-187.75`, `007` is `7`.
    pub(crate) literal: String,
    /// The value of `literal`.
    pub(crate) value: f64,
    /// Whether it is printed as a percentage (`20%`, `%20`, `7 %`).
    pub(crate) percent: bool,
}

/// A printed identifier-like token: a word with a digit in it that is not a
/// date or a plain amount (`BW-20418`, `2026/0153`, `004417`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IdentMention {
    pub(crate) at: Position,
    /// The token without surrounding punctuation.
    pub(crate) text: String,
}

/// Everything a document offers, each list in reading order.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Candidates {
    pub(crate) dates: Vec<DateMention>,
    pub(crate) numbers: Vec<NumberMention>,
    pub(crate) idents: Vec<IdentMention>,
    /// ISO 4217 codes of the currencies the document names, without
    /// duplicates, in order of first appearance.
    pub(crate) currencies: Vec<&'static str>,
    /// Whether the document calls itself a credit note. Such a document may
    /// print amounts without a minus sign that are meant as negative.
    pub(crate) credit_note: bool,
}

impl Candidates {
    /// Reads the candidates of `pages` (the text as printed).
    pub(crate) fn new(pages: &[String]) -> Self {
        let lines = lines_of(pages);
        let found: Vec<Vec<Found>> = lines.iter().map(|line| dates_in(line.text)).collect();
        let dates = date_mentions(&lines, &found, document_order(pages));
        let mut tally = Tally::default();
        let words: Vec<Vec<Word>> = lines
            .iter()
            .zip(&found)
            .map(|(line, dates)| words_of(line.text, dates, &mut tally))
            .collect();
        let lean = tally.lean();
        let mut numbers = Vec::new();
        let mut idents = Vec::new();
        for (line, line_words) in lines.iter().zip(&words) {
            for word in line_words {
                let at = Position { page: line.page, line: line.line, start: word.start };
                let number = read_number(&word.text, word.wrapped, lean);
                let is_number = number.is_some();
                if let Some((literal, value)) = number {
                    numbers.push(NumberMention { at, literal, value, percent: word.percent });
                }
                if !word.percent && is_identifier(&word.text, is_number) {
                    idents.push(IdentMention { at, text: word.text.clone() });
                }
            }
        }
        Self {
            dates,
            numbers,
            idents,
            currencies: currencies_of(&lines),
            credit_note: lines.iter().any(|line| names_a_credit_note(line.text)),
        }
    }
}

/// What a credit note calls itself, as case- and accent-folded words, in the
/// covered languages. Only names that mean nothing else are listed.
const CREDIT_NOTE: &[&str] = &[
    "credit note",
    "credit memo",
    "gutschrift",
    "rechnungskorrektur",
    "stornorechnung",
    "facture d avoir",
    "avoir n",
    "note de credit",
    "nota de credito",
    "factura rectificativa",
    "nota di credito",
    "creditnota",
    "creditfactuur",
    "iade faturasi",
];

/// Whether `line` has one of the names of a credit note as whole words.
fn names_a_credit_note(line: &str) -> bool {
    let words = crate::text::words(line);
    CREDIT_NOTE.iter().any(|name| {
        let parts: Vec<&str> = name.split(' ').collect();
        words.windows(parts.len()).any(|window| window.iter().zip(&parts).all(|(a, b)| a == b))
    })
}

/// A line of a page with its indices.
struct Printed<'a> {
    page: usize,
    line: usize,
    text: &'a str,
}

fn lines_of(pages: &[String]) -> Vec<Printed<'_>> {
    pages
        .iter()
        .enumerate()
        .flat_map(|(page, text)| {
            text.lines().enumerate().map(move |(line, text)| Printed { page, line, text })
        })
        .collect()
}

/// The order in which a date with both day and month at most 12 is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    DayFirst,
    MonthFirst,
}

/// The order the document shows for its open dates: a written pattern such
/// as `dd/mm/yyyy` decides, and otherwise the dates that are not open.
fn document_order(pages: &[String]) -> Option<Order> {
    let text = pages.join("\n").to_lowercase();
    let day_first = ["dd/mm/yyyy", "dd-mm-yyyy", "dd.mm.yyyy"].iter().any(|p| text.contains(*p));
    let month_first = ["mm/dd/yyyy", "mm-dd-yyyy", "mm.dd.yyyy"].iter().any(|p| text.contains(*p));
    match (day_first, month_first) {
        (true, false) => Some(Order::DayFirst),
        (false, true) => Some(Order::MonthFirst),
        _ => None,
    }
}

/// The separator of a numeric date (`/`, `-`, `.`): its first non-digit.
fn separator(text: &str) -> Option<char> {
    text.chars().find(|c| !c.is_ascii_digit())
}

/// The order a date that is not open shows, when its day/month shape is
/// `number sep number sep yyyy` and one of its numbers is above 12.
fn order_shown(text: &str) -> Option<(char, Order)> {
    let sep = separator(text)?;
    let parts: Vec<&str> = text.split(sep).collect();
    let [first, second, year] = parts.as_slice() else { return None };
    if !(digits(first, 1..=2) && digits(second, 1..=2) && digits(year, 4..=4)) {
        return None;
    }
    let first: u32 = first.parse().ok()?;
    let second: u32 = second.parse().ok()?;
    let order = if first > 12 {
        Order::DayFirst
    } else if second > 12 {
        Order::MonthFirst
    } else {
        return None;
    };
    Some((sep, order))
}

/// Whether `text` is all ASCII digits and its length is in `len`.
fn digits(text: &str, len: std::ops::RangeInclusive<usize>) -> bool {
    len.contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

/// The dates of the document in reading order. An open date takes the
/// document's order, or else the order of the non-open dates that use the
/// same separator if they all agree; otherwise it stays open.
fn date_mentions(
    lines: &[Printed<'_>],
    found: &[Vec<Found>],
    document: Option<Order>,
) -> Vec<DateMention> {
    let mut shown: HashMap<char, Vec<Order>> = HashMap::new();
    for (line, list) in lines.iter().zip(found) {
        for f in list {
            if matches!(f.reading, Reading::Certain(_))
                && let Some((sep, order)) = order_shown(&line.text[f.start..f.end])
            {
                shown.entry(sep).or_default().push(order);
            }
        }
    }
    let mut out = Vec::new();
    for (line, list) in lines.iter().zip(found) {
        for f in list {
            let at = Position { page: line.page, line: line.line, start: f.start };
            match f.reading {
                Reading::Certain(date) => out.push(DateMention { at, date, swapped: None }),
                Reading::Open { day_first, month_first } => {
                    let sep = separator(&line.text[f.start..f.end]);
                    let local =
                        sep.and_then(|sep| unanimous(shown.get(&sep).map_or(&[], Vec::as_slice)));
                    out.push(match document.or(local) {
                        Some(Order::DayFirst) => DateMention { at, date: day_first, swapped: None },
                        Some(Order::MonthFirst) => {
                            DateMention { at, date: month_first, swapped: None }
                        }
                        None => DateMention { at, date: day_first, swapped: Some(month_first) },
                    });
                }
            }
        }
    }
    out
}

/// The order all of `orders` show, if there is one and they agree.
fn unanimous(orders: &[Order]) -> Option<Order> {
    let (first, rest) = orders.split_first()?;
    rest.iter().all(|o| o == first).then_some(*first)
}

/// A token of a line that may be a number or an identifier.
struct Word {
    /// Byte offset of the first character of `text` in the line.
    start: usize,
    /// The token without its surrounding punctuation.
    text: String,
    /// Whether it is written as a percentage.
    percent: bool,
    /// Whether it was written as `(...)`.
    wrapped: bool,
}

/// A token of a line before the percentage and time rules are applied.
struct Part {
    start: usize,
    core: String,
    wrapped: bool,
}

/// Counts the amounts of the document that end in a comma or a point and
/// exactly two digits. More commas than points means the document writes its
/// decimals with a comma.
#[derive(Default)]
struct Tally {
    commas: usize,
    points: usize,
}

impl Tally {
    fn count(&mut self, core: &str) {
        self.commas += usize::from(ends_in_two_digits(core, ','));
        self.points += usize::from(ends_in_two_digits(core, '.'));
    }

    fn lean(&self) -> Lean {
        match self.commas.cmp(&self.points) {
            Ordering::Greater => Lean::Comma,
            Ordering::Less => Lean::Point,
            Ordering::Equal => Lean::Tie,
        }
    }
}

/// Which separator the document uses for decimals.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lean {
    Comma,
    Point,
    Tie,
}

fn ends_in_two_digits(core: &str, sep: char) -> bool {
    core.rsplit_once(sep).is_some_and(|(_, tail)| digits(tail, 2..=2))
}

/// The words of one line in order, with their percentage flags. Dates of the
/// line are hidden first, so they are not read again.
fn words_of(line: &str, dates: &[Found], tally: &mut Tally) -> Vec<Word> {
    let masked = mask(line, dates);
    let parts: Vec<Part> =
        grouped(&masked).into_iter().map(|(start, end)| part(&masked, start, end)).collect();
    for part in &parts {
        tally.count(&part.core);
    }
    let mut words = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if !has_digit(&part.core) || is_time(&part.core) {
            continue;
        }
        // A `Label:127` keeps only what follows the last colon.
        let (start, text) = match part.core.rfind(':') {
            Some(colon) => (part.start + colon + 1, part.core[colon + 1..].to_owned()),
            None => (part.start, part.core.clone()),
        };
        if has_digit(&text) {
            words.push(Word { start, text, percent: is_percent(&parts, i), wrapped: part.wrapped });
        }
    }
    words
}

/// The line with every date replaced by spaces of the same length, so the
/// offsets of the remaining text stay as printed.
fn mask(line: &str, dates: &[Found]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    for date in dates {
        out.push_str(&line[copied..date.start]);
        out.extend(std::iter::repeat_n(' ', date.end - date.start));
        copied = date.end;
    }
    out.push_str(&line[copied..]);
    out
}

fn has_digit(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_digit())
}

/// The byte ranges of the whitespace-separated pieces of `text`.
fn pieces(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut open = None;
    for (at, c) in text.char_indices() {
        match (c.is_whitespace(), open) {
            (false, None) => open = Some(at),
            (true, Some(start)) => {
                out.push((start, at));
                open = None;
            }
            _ => {}
        }
    }
    if let Some(start) = open {
        out.push((start, text.len()));
    }
    out
}

/// The tokens of `text`: its pieces, except that digit groups separated by
/// one grouping space form one token when the first group has one to three
/// digits and every following group starts with exactly three digits.
fn grouped(text: &str) -> Vec<(usize, usize)> {
    let pieces = pieces(text);
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&(start, mut end)) = pieces.get(i) {
        i += 1;
        if digits(&text[start..end], 1..=3) {
            while let Some(&(next_start, next_end)) = pieces.get(i) {
                let mut gap = text[end..next_start].chars();
                let single_space = matches!(
                    (gap.next(), gap.next()),
                    (Some(c), None) if GROUP_SPACES.contains(&c)
                );
                let group = &text[next_start..next_end];
                let leading = group.bytes().take_while(u8::is_ascii_digit).count();
                if !single_space || leading != 3 {
                    break;
                }
                end = next_end;
                i += 1;
            }
        }
        out.push((start, end));
    }
    out
}

/// The token `text[start..end]` with its punctuation stripped, and whether
/// it was written as `(...)`.
fn part(text: &str, start: usize, end: usize) -> Part {
    let raw = &text[start..end];
    let edge = |c: char| EDGE.contains(&c);
    let lead = raw.len() - raw.trim_start_matches(edge).len();
    let core = raw.trim_start_matches(edge).trim_end_matches(edge).trim_end_matches('.');
    Part {
        start: start + lead,
        core: core.to_owned(),
        wrapped: raw.starts_with('(') && raw.ends_with(')'),
    }
}

/// `12:41`, `9:05:30`: a clock time, which is never a value.
fn is_time(core: &str) -> bool {
    let two = |s: &str| digits(s, 2..=2);
    let parts: Vec<&str> = core.split(':').collect();
    match parts.as_slice() {
        [h, m] => digits(h, 1..=2) && two(m),
        [h, m, s] => digits(h, 1..=2) && two(m) && two(s),
        _ => false,
    }
}

/// Whether the token at `i` is a percentage: it contains `%`, the next token
/// is `%`, or the previous token is `%` and the one before it has no digit.
fn is_percent(parts: &[Part], i: usize) -> bool {
    let Some(part) = parts.get(i) else { return false };
    let is_sign = |p: Option<&Part>| p.is_some_and(|p| p.core == "%");
    let before = i.checked_sub(1).and_then(|j| parts.get(j));
    let before_before = i.checked_sub(2).and_then(|j| parts.get(j));
    part.core.contains('%')
        || is_sign(parts.get(i + 1))
        || (is_sign(before) && !before_before.is_some_and(|p| has_digit(&p.core)))
}

/// The value of a token read as an amount, as its JSON literal: `1.450,00`
/// is `1450.00`, `(1.234,50)` is `-1234.50`. `None` when it is not an amount.
fn read_number(text: &str, wrapped: bool, lean: Lean) -> Option<(String, f64)> {
    if text.chars().any(char::is_alphabetic) {
        return None;
    }
    let unsigned = text.replace('%', "");
    let is_sign = |c: char| SIGNS.contains(&c);
    let mut body = unsigned.as_str();
    body = body.strip_prefix(is_sign).or_else(|| body.strip_suffix(is_sign)).unwrap_or(body);
    body = body.strip_prefix('+').unwrap_or(body);
    let mut negative = false;
    if let Some(rest) = body.strip_prefix(['-', '\u{2212}']).or_else(|| body.strip_suffix('-')) {
        negative = true;
        body = rest;
    }
    let edges_are_digits = body.starts_with(|c: char| c.is_ascii_digit())
        && body.ends_with(|c: char| c.is_ascii_digit());
    let allowed = body.chars().all(|c| {
        c.is_ascii_digit() || matches!(c, '.' | ',' | '\'' | '’') || GROUP_SPACES.contains(&c)
    });
    if !edges_are_digits || !allowed {
        return None;
    }
    let clean: String =
        body.chars().filter(|c| !matches!(*c, '\'' | '’') && !GROUP_SPACES.contains(c)).collect();
    let (whole, fraction) = split_decimal(&clean, lean)?;
    let whole = match whole.trim_start_matches('0') {
        "" => "0".to_owned(),
        digits => digits.to_owned(),
    };
    let nonzero = whole != "0" || fraction.as_ref().is_some_and(|f| f.bytes().any(|b| b != b'0'));
    let negate = nonzero && (negative || (wrapped && fraction.is_some()));
    let mut literal = String::new();
    if negate {
        literal.push('-');
    }
    literal.push_str(&whole);
    if let Some(fraction) = &fraction {
        literal.push('.');
        literal.push_str(fraction);
    }
    let value = plain_decimal(&literal)?;
    Some((literal, value))
}

/// Splits the digits and separators of an amount into its whole and decimal
/// parts. Among them, the last kind of separator is the decimal one when both
/// kinds occur; a lone separator followed by exactly three digits and preceded
/// by one to three digits is a thousands separator unless the document uses
/// it for decimals.
fn split_decimal(clean: &str, lean: Lean) -> Option<(String, Option<String>)> {
    let dots = clean.matches('.').count();
    let commas = clean.matches(',').count();
    match (dots, commas) {
        (0, 0) => Some((clean.to_owned(), None)),
        (0, 1) | (1, 0) => {
            let at = clean.find(['.', ','])?;
            let sep = if clean[at..].starts_with('.') { '.' } else { ',' };
            let before = &clean[..at];
            let after = &clean[at + 1..];
            let decimal_here = match sep {
                ',' => lean == Lean::Comma,
                _ => lean == Lean::Point,
            };
            let thousands =
                (1..=3).contains(&before.len()) && digits(after, 3..=3) && !decimal_here;
            if thousands {
                Some((clean.replace(['.', ','], ""), None))
            } else {
                Some((before.to_owned(), Some(after.to_owned())))
            }
        }
        _ if dots > 0 && commas > 0 => {
            let at = clean.rfind(['.', ','])?;
            let count = if clean[at..].starts_with('.') { dots } else { commas };
            if count != 1 {
                return None;
            }
            Some((clean[..at].replace(['.', ','], ""), Some(clean[at + 1..].to_owned())))
        }
        _ => Some((clean.replace(['.', ','], ""), None)),
    }
}

/// Whether `text` is an identifier: a token with a digit made of letters,
/// digits and `/ - _ .`, starting with a letter or digit. A number with a
/// point in it is not one, and a plain number needs at least three digits.
fn is_identifier(text: &str, is_number: bool) -> bool {
    has_digit(text)
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
        && !(is_number && text.contains('.'))
        && !(digits(text, 1..=2))
}

/// The currencies named in the document, in order of first appearance. A
/// token is read the way `due_currency` reads the lines it considers.
fn currencies_of(lines: &[Printed<'_>]) -> Vec<&'static str> {
    let mut codes = Vec::new();
    for line in lines {
        let tokens = line.text.split(|c: char| {
            c.is_whitespace() || c.is_ascii_digit() || matches!(c, '.' | ',' | ':' | '(' | ')')
        });
        for token in tokens {
            if token.len() == 3 && token.bytes().all(|b| b.is_ascii_uppercase()) {
                if let Some(code) = iso_code(token) {
                    note(&mut codes, code);
                }
            } else if let Some(code) = unambiguous_code(token) {
                note(&mut codes, code);
            } else {
                for c in token.chars() {
                    if let Some(code) = unambiguous_code(c.encode_utf8(&mut [0; 4])) {
                        note(&mut codes, code);
                    }
                }
            }
        }
    }
    codes
}

fn note(codes: &mut Vec<&'static str>, code: &'static str) {
    if !codes.contains(&code) {
        codes.push(code);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    #[test]
    fn a_credit_note_is_recognised_by_its_name() {
        for line in [
            "GUTSCHRIFT Nr. G-2026-0093",
            "Credit Note CN-17",
            "Nota de crédito 2026/12",
            "FACTURE D'AVOIR",
            "Avoir n° 2026-004",
            "İADE FATURASI",
            "Creditnota 2026-0031",
        ] {
            assert!(super::Candidates::new(&[line.to_owned()]).credit_note, "{line}");
        }
        for line in [
            "RECHNUNG Nr. RE-2026-00731",
            "Merci d'avoir choisi notre maison",
            "Credit card ending 1129",
            "Thank you for your note",
        ] {
            assert!(!super::Candidates::new(&[line.to_owned()]).credit_note, "{line}");
        }
    }
    use super::*;

    type Case<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, bool)], &'a [&'a str]);

    fn of(lines: &[&str]) -> Candidates {
        Candidates::new(&[lines.join("\n")])
    }

    fn owned(numbers: &[(&str, bool)]) -> Vec<(String, bool)> {
        numbers.iter().map(|(literal, percent)| ((*literal).to_owned(), *percent)).collect()
    }

    fn owned_strs(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| (*t).to_owned()).collect()
    }

    fn dates(c: &Candidates) -> Vec<String> {
        c.dates.iter().map(|d| d.date.to_string()).collect()
    }

    fn numbers(c: &Candidates) -> Vec<(String, bool)> {
        c.numbers.iter().map(|n| (n.literal.clone(), n.percent)).collect()
    }

    fn idents(c: &Candidates) -> Vec<String> {
        c.idents.iter().map(|i| i.text.clone()).collect()
    }

    /// A date as (day-first reading, month-first reading when open).
    fn read(c: &Candidates) -> Vec<(String, Option<String>)> {
        c.dates.iter().map(|d| (d.date.to_string(), d.swapped.map(|s| s.to_string()))).collect()
    }

    fn pair(date: &str, swapped: Option<&str>) -> (String, Option<String>) {
        (date.to_owned(), swapped.map(str::to_owned))
    }

    #[test]
    fn single_lines_are_read_the_way_a_bookkeeper_reads_them() {
        let cases: &[Case<'_>] = &[
            ("Invoice date: 3 March 2026", &["2026-03-03"], &[], &[]),
            ("Rechnungsdatum: 17.02.2026", &["2026-02-17"], &[], &[]),
            ("RECHNUNG Nr. RE-2026-00731", &[], &[], &["RE-2026-00731"]),
            ("Kundennummer: 40992", &[], &[("40992", false)], &["40992"]),
            ("Receipt 004417", &[], &[("4417", false)], &["004417"]),
            ("14/07/2026  12:41", &["2026-07-14"], &[], &[]),
            (
                "Fachbücher (7 %)        25     32,00 €     800,00 €",
                &[],
                &[("7", true), ("25", false), ("32.00", false), ("800.00", false)],
                &[],
            ),
            (
                "MwSt 19 % auf 1.450,00        275,50 €",
                &[],
                &[("19", true), ("1450.00", false), ("275.50", false)],
                &[],
            ),
            ("TVA 20 %        164,90 €", &[], &[("20", true), ("164.90", false)], &[]),
            ("Hesaplanan KDV (%20)   4.600,00 TL", &[], &[("20", true), ("4600.00", false)], &[]),
            ("Less discount 5%   -187.75", &[], &[("5", true), ("-187.75", false)], &[]),
            ("Sales Tax 8.25%   $44.22", &[], &[("8.25", true), ("44.22", false)], &[]),
            ("Total payable   £4,951.00", &[], &[("4951.00", false)], &[]),
            ("Büyükdere Cad. No:127 Şişli / İstanbul", &[], &[("127", false)], &["127"]),
            (
                "Pipette set P20/P200/P1000    3    412.00    1,236.00",
                &[],
                &[("3", false), ("412.00", false), ("1236.00", false)],
                &["P20/P200/P1000"],
            ),
            ("Paid by card ****1129. Thank you!", &[], &[], &[]),
            ("Montant 1 234,50 €", &[], &[("1234.50", false)], &[]),
            ("Qty 2 10,00", &[], &[("2", false), ("10.00", false)], &[]),
            ("Fattura n. 47/2026 del 09.04.2026", &["2026-04-09"], &[], &["47/2026"]),
            ("Ref INV-2026.01.15", &[], &[], &["INV-2026.01.15"]),
            ("Sep 14, 2026", &["2026-09-14"], &[], &[]),
            ("Credit (1.234,50)", &[], &[("-1234.50", false)], &[]),
            ("Betrag 50,00-", &[], &[("-50.00", false)], &[]),
            ("Nr 007", &[], &[("7", false)], &["007"]),
            ("0,00", &[], &[("0.00", false)], &[]),
        ];
        for (line, date_texts, number_texts, ident_texts) in cases {
            let c = of(&[line]);
            assert_eq!(dates(&c), owned_strs(date_texts), "dates of {line}");
            assert_eq!(numbers(&c), owned(number_texts), "numbers of {line}");
            assert_eq!(idents(&c), owned_strs(ident_texts), "identifiers of {line}");
        }
    }

    #[test]
    fn amounts_of_one_document_share_one_convention() {
        let c = of(&["Oluklu koli 40x30   2.000   14,00   28.000,00", "Toplam 40.600,00"]);
        assert_eq!(
            numbers(&c),
            owned(&[("2000", false), ("14.00", false), ("28000.00", false), ("40600.00", false)])
        );
        assert_eq!(idents(&c), owned_strs(&["40x30"]));

        let c = of(&["Brochures 2,000  0.84  1,680.00", "Total 1,680.00"]);
        assert_eq!(
            numbers(&c),
            owned(&[("2000", false), ("0.84", false), ("1680.00", false), ("1680.00", false)])
        );

        let c = of(&["Weight 1.234"]);
        assert_eq!(numbers(&c), owned(&[("1234", false)]));
        assert!(idents(&c).is_empty());
    }

    #[test]
    fn open_dates_take_the_order_the_document_shows() {
        let c = of(&["Invoice Date  03/04/2026", "Due Date  04/03/2026"]);
        assert_eq!(
            read(&c),
            vec![pair("2026-04-03", Some("2026-03-04")), pair("2026-03-04", Some("2026-04-03"))]
        );

        let c = of(&["Issued: 11/06/2026 (DD/MM/YYYY)"]);
        assert_eq!(read(&c), vec![pair("2026-06-11", None)]);
        let c = of(&["Issued: 11/06/2026 (MM/DD/YYYY)"]);
        assert_eq!(read(&c), vec![pair("2026-11-06", None)]);

        let c = of(&["Fatura Tarihi: 09-01-2026", "Son Ödeme Tarihi: 24-01-2026"]);
        assert_eq!(read(&c), vec![pair("2026-01-09", None), pair("2026-01-24", None)]);

        let c = of(&["Date 05/06/2026", "Shipped 06/25/2026"]);
        assert_eq!(read(&c), vec![pair("2026-05-06", None), pair("2026-06-25", None)]);
    }

    #[test]
    fn currencies_are_named_in_order_of_first_appearance() {
        let c = of(&[
            "Total due GBP 526.80",
            "Toplam 27.600,00 TL",
            "Total 989,40 €",
            "Subtotal $155.00",
        ]);
        assert_eq!(c.currencies, vec!["GBP", "TRY", "EUR"]);
    }

    #[test]
    fn positions_count_pages_and_lines_from_their_start() {
        let c = of(&["a", "  Total 5,00"]);
        assert_eq!(c.numbers[0].at, Position { page: 0, line: 1, start: 8 });

        let c = Candidates::new(&["Paid 2".to_owned(), "a\n  Total 5,00".to_owned()]);
        assert_eq!(c.numbers[1].at, Position { page: 1, line: 1, start: 8 });
    }

    #[test]
    fn empty_documents_give_no_candidates() {
        assert_eq!(Candidates::new(&[]), Candidates::default());
        assert_eq!(Candidates::new(&["   ".to_owned()]), Candidates::default());
    }

    #[test]
    fn long_inputs_finish_quickly() {
        let line = "1".repeat(100_000);
        let c = Candidates::new(&[line]);
        assert_eq!(idents(&c).len(), 1);

        let page = vec!["Total 5,00"; 20_000].join("\n");
        let c = Candidates::new(&[page]);
        assert_eq!(c.numbers.len(), 20_000);
    }
}
