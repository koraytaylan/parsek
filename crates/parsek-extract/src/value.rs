//! Typed cell values, their canonical text form, and the lenient parsers
//! used both for human edits during review and for model output that
//! ignored the grammar.
//!
//! # Canonical form
//!
//! Every [`Value`] has exactly one canonical text ([`canonical`]): `""` for
//! [`Value::Null`], ISO-8601 `YYYY-MM-DD` for dates, the shortest decimal that
//! round-trips the `f64` (never an exponent, `.` as decimal point, no
//! grouping) for numbers, `true`/`false` for booleans, and the text itself for
//! text. [`parse_canonical`] accepts every canonical form, so
//! `parse_canonical(kind, &canonical(&v)) == Ok(v)` for every value a kind
//! can hold (within the digit limits documented there).
//!
//! The human formats accepted by [`parse_canonical`] are listed in its
//! documentation.

use std::fmt;
use std::str::FromStr;

use crate::currency::{is_currency_word, leading_symbol, trailing_symbol};
use crate::text::{fold, month_number};

/// Most integer digits (without leading zeros) a number may have: ten
/// trillion covers totals in every currency, including high-denomination
/// ones (IDR, VND, IRR).
pub(crate) const MAX_INTEGER_DIGITS: usize = 13;
/// Most fraction digits (without trailing zeros) a number may have: enough
/// for unit prices and exchange rates.
pub(crate) const MAX_FRACTION_DIGITS: usize = 6;
/// Most significant digits in total. Every decimal with at most 15
/// significant digits converts to a distinct `f64` whose shortest
/// round-trip form is that same decimal, so numbers within these limits
/// survive text → `f64` → [`canonical`] digit for digit.
pub(crate) const MAX_SIGNIFICANT_DIGITS: usize = 15;

/// Longest input the number and date parsers look at; longer text is never a
/// single number or date.
const MAX_SCALAR_INPUT: usize = 64;

/// The kind of data a column holds; it decides how values are constrained,
/// parsed and validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Free text, copied verbatim on a single line.
    Text,
    /// A decimal number (amount, quantity, rate, …).
    Number,
    /// A calendar date.
    Date,
    /// A true/false flag.
    Boolean,
    /// Unknown: text, number or boolean, decided per value.
    Any,
}

/// A validated calendar date in the proleptic Gregorian calendar, years
/// 1 through 9999.
///
/// Ordering is chronological. [`Display`](fmt::Display) and
/// [`FromStr`] use ISO-8601 `YYYY-MM-DD`; `FromStr` is strict (use
/// [`parse_canonical`] with [`Kind::Date`] for human formats).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

impl Date {
    /// Returns the date, or `None` if it does not exist (`year` outside
    /// `1..=9999`, `month` outside `1..=12`, or `day` beyond the month's
    /// length, honouring leap years).
    pub fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        let valid = (1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && day >= 1
            && day <= days_in_month(year, month);
        valid.then_some(Self { year, month, day })
    }

    /// The year, `1..=9999`.
    pub fn year(self) -> u16 {
        self.year
    }

    /// The month, `1..=12`.
    pub fn month(self) -> u8 {
        self.month
    }

    /// The day of the month, `1..=31`.
    pub fn day(self) -> u8 {
        self.day
    }
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl FromStr for Date {
    type Err = ParseError;

    /// Parses exactly `YYYY-MM-DD`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_iso_date(s).unwrap_or_else(|| Err(ParseError::InvalidDate { text: excerpt(s) }))
    }
}

/// Parses strict ISO `YYYY-MM-DD`: `None` if the shape is wrong,
/// `Some(Err(ImpossibleDate))` if the shape is right but the date does not
/// exist.
fn parse_iso_date(s: &str) -> Option<Result<Date, ParseError>> {
    let b = s.as_bytes();
    let shape = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !shape {
        return None;
    }
    let year = s.get(0..4)?.parse().ok()?;
    let month = s.get(5..7)?.parse().ok()?;
    let day = s.get(8..10)?.parse().ok()?;
    Some(Date::new(year, month, day).ok_or_else(|| ParseError::ImpossibleDate { text: excerpt(s) }))
}

/// One cell value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// No value: the document does not state it.
    Null,
    /// Text, trimmed and single-line when produced by extraction.
    Text(String),
    /// A finite number.
    Number(f64),
    /// A calendar date.
    Date(Date),
    /// A true/false flag.
    Bool(bool),
}

impl Value {
    /// `true` for [`Value::Null`].
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// Returns the canonical text of `value`: `""` for [`Value::Null`], ISO
/// `YYYY-MM-DD` for dates, the shortest round-trip decimal for numbers
/// (`1234.5`, `-0.25`, `1000000`; never an exponent, negative zero is
/// `0`), `true`/`false`, and text verbatim.
///
/// Numbers are expected to be finite; a non-finite number (which this crate
/// never produces) renders as Rust formats it (`NaN`, `inf`).
pub fn canonical(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Text(text) => text.clone(),
        Value::Number(n) if *n == 0.0 => "0".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Date(date) => date.to_string(),
        Value::Bool(b) => b.to_string(),
    }
}

/// Parses `text` as a value of `kind`: the inverse of [`canonical`], lenient
/// towards the human formats listed below. Used when a person edits a cell
/// during review, and for model output that ignored the grammar.
///
/// # Accepted formats
///
/// Besides the canonical forms, input is accepted leniently where that is
/// unambiguous:
///
/// **Numbers** ([`Kind::Number`]):
/// * surrounding whitespace and, before or after the number, a currency
///   symbol (`€ $ £ ¥ ₺ ₹ ₽ …`, also `US$`, `R$`, …), an ISO 4217 code in
///   upper or lower case (`EUR`, `try`) or a conventional local abbreviation
///   (`TL`, `kr`, `Fr.`, `zł`, `Kč`, `Ft`, `lei`, `лв`, `руб.`, `Rs.`, `euro`,
///   …). Any other word — magnitude suffixes (`1.5k`, `12 Mio`, `3 bn`),
///   units, labels (`No. 5`) — makes the input invalid: amounts are never
///   silently scaled or stripped of meaning;
/// * a sign: leading `+`, `-`, `−` (U+2212), a trailing `-` (`50,00-`) or
///   enclosing parentheses (`(1,234.50)`) for negatives;
/// * grouping with spaces (also no-break and thin spaces) or apostrophes
///   (`1 234,50`, `1'234.50`), which must form groups of three digits;
/// * `.` and `,` as decimal or grouping separator, decided as follows:
///   - both present: the one that occurs last is the decimal separator, the
///     other must group by three (`1.234,50`, `1,234.50`);
///   - one of them occurring several times: grouping (`1.234.567`);
///   - a single `.`: always the decimal point, because that is the canonical
///     form (`1.234` is one point two three four);
///   - a single `,`: the decimal comma (`1,5`, `0,125`, `1234,567`), **except**
///     when it is followed by exactly three digits and preceded by one to
///     three digits without leading zero (`1,234`): English readers mean
///     1234 and continental readers 1.234, so this is rejected as
///     [`ParseError::AmbiguousNumber`].
///
/// Exponents and percent signs are rejected. Numbers are limited to 13
/// integer digits, 6 fraction digits and 15 significant digits in total
/// (leading and trailing zeros do not count), so that every accepted number
/// is held exactly by an `f64` at its written precision; longer numbers are
/// [`ParseError::NumberOutOfRange`].
///
/// **Dates** ([`Kind::Date`]):
/// * year first: `2026-01-31`, `2026/01/31`, `2026.01.31`;
/// * dotted, always day first (the convention everywhere dots are used):
///   `31.01.2026`, `31. 1. 2026`;
/// * slash or dash with the year last: day first if the first number is
///   above 12 (`31/01/2026`), month first if the second is
///   (`01/31/2026`), the same date if both are equal; otherwise
///   (`01/02/2026`) the order cannot be known and the input is rejected as
///   [`ParseError::AmbiguousDate`];
/// * a month name or abbreviation in English, German, French, Spanish,
///   Italian, Dutch, Portuguese or Turkish in any order with a day and a
///   four-digit year: `31 January 2026`, `Jan 31, 2026`, `31. Januar 2026`,
///   `31 de enero de 2026`, `31 Ocak 2026`, `31st Jan 2026`.
///
/// Two-digit years are rejected (the century is a guess); impossible dates
/// (`2026-02-30`) are [`ParseError::ImpossibleDate`].
///
/// **Booleans** ([`Kind::Boolean`]), case- and accent-insensitive:
/// `true/false`, `yes/no`, `y/n`, `1/0`, `x` and `✓`/`✔` (true),
/// `ja/nein`, `wahr/falsch`, `oui/non`, `vrai/faux`, `sí/si/no`,
/// `verdadero/falso`, `vero/falso`, `ja/nee`, `waar/onwaar`, `sim/não`,
/// `verdadeiro/falso`, `evet/hayır`, `doğru/yanlış`.
///
/// **Text** ([`Kind::Text`]) is trimmed and otherwise kept verbatim.
///
/// **Any** ([`Kind::Any`]) converts only exact canonical forms (`true`,
/// `false`, `YYYY-MM-DD`, a plain decimal without leading zeros); everything
/// else stays text, so identifiers such as `007` or `1.234` keep their exact
/// spelling.
///
/// For every kind, an empty or whitespace-only input is [`Value::Null`].
///
/// `parse_canonical(kind, &canonical(&v)) == Ok(v)` holds for every value
/// this crate produces or accepts. For numbers that domain is the finite
/// numbers within the digit limits above, as written in canonical form; a
/// number outside it (say `1e-63`, `1e20`, or `0.1 + 0.2`, whose canonical
/// form has 17 significant digits) is rejected by [`Kind::Number`] and is
/// text for [`Kind::Any`].
///
/// # Errors
///
/// A [`ParseError`] whose message tells the user what was wrong and what to
/// write instead, when `text` is not a valid value of `kind` or is ambiguous.
/// [`Kind::Text`] and [`Kind::Any`] never fail.
pub fn parse_canonical(kind: Kind, text: &str) -> Result<Value, ParseError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    match kind {
        Kind::Text => Ok(Value::Text(trimmed.to_owned())),
        Kind::Number => parse_number(trimmed).map(Value::Number),
        Kind::Date => parse_date(trimmed).map(Value::Date),
        Kind::Boolean => parse_bool(trimmed).map(Value::Bool),
        Kind::Any => Ok(parse_any_strict(trimmed)),
    }
}

/// `true` when a decimal with integer digits `int` and fraction digits
/// `frac` lies within [`MAX_INTEGER_DIGITS`], [`MAX_FRACTION_DIGITS`] and
/// [`MAX_SIGNIFICANT_DIGITS`] (leading zeros of `int` and trailing zeros of
/// `frac` do not count).
fn within_limits(int: &str, frac: &str) -> bool {
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let significant =
        if int.is_empty() { frac.trim_start_matches('0').len() } else { int.len() + frac.len() };
    int.len() <= MAX_INTEGER_DIGITS
        && frac.len() <= MAX_FRACTION_DIGITS
        && significant <= MAX_SIGNIFICANT_DIGITS
}

/// Parses a JSON-style plain decimal literal, `-?(0|[1-9][0-9]*)(\.[0-9]+)?`
/// without exponent, within the digit limits. `None` for any other literal.
pub(crate) fn plain_decimal(literal: &str) -> Option<f64> {
    let unsigned = literal.strip_prefix('-').unwrap_or(literal);
    let (int, frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let shape = !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && (int == "0" || !int.starts_with('0'))
        && (frac.is_empty() != unsigned.contains('.'))
        && frac.bytes().all(|b| b.is_ascii_digit());
    if !shape || !within_limits(int, frac) {
        return None;
    }
    let value: f64 = literal.parse().ok()?;
    Some(if value == 0.0 { 0.0 } else { value })
}

/// Converts only exact canonical forms; anything else is text.
pub(crate) fn parse_any_strict(trimmed: &str) -> Value {
    match trimmed {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if let Some(Ok(date)) = parse_iso_date(trimmed) {
        return Value::Date(date);
    }
    if let Some(n) = plain_decimal(trimmed) {
        return Value::Number(n);
    }
    Value::Text(trimmed.to_owned())
}

/// Why a text could not be parsed as a value of a [`Kind`]. Messages are
/// user-presentable and quote (an excerpt of) the offending text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseError {
    /// Not a number in any accepted format.
    InvalidNumber {
        /// Excerpt of the rejected text.
        text: String,
    },
    /// A number with more digits than an `f64` holds exactly at the written
    /// precision: more than 13 integer digits, 6 fraction digits or 15
    /// significant digits.
    NumberOutOfRange {
        /// Excerpt of the rejected text.
        text: String,
    },
    /// A number whose separators can be read two ways (`1,234`).
    AmbiguousNumber {
        /// Excerpt of the rejected text.
        text: String,
    },
    /// Not a date in any accepted format.
    InvalidDate {
        /// Excerpt of the rejected text.
        text: String,
    },
    /// A date whose day/month order cannot be determined (`01/02/2026`).
    AmbiguousDate {
        /// Excerpt of the rejected text.
        text: String,
    },
    /// A well-formed date that does not exist (`2026-02-30`).
    ImpossibleDate {
        /// Excerpt of the rejected text.
        text: String,
    },
    /// Not a recognised yes/no value.
    InvalidBoolean {
        /// Excerpt of the rejected text.
        text: String,
    },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidNumber { text } => write!(
                f,
                "“{text}” is not a number. Write digits with an optional decimal separator, \
                 e.g. 1234.50 or 1.234,50."
            ),
            Self::NumberOutOfRange { text } => write!(
                f,
                "“{text}” has too many digits: at most {MAX_INTEGER_DIGITS} before and \
                 {MAX_FRACTION_DIGITS} after the decimal point ({MAX_SIGNIFICANT_DIGITS} in total) \
                 are supported."
            ),
            Self::AmbiguousNumber { text } => write!(
                f,
                "“{text}” is ambiguous: the comma could be a thousands separator or a decimal \
                 comma. Write it with “.” as the decimal point, e.g. 1234 or 1.234."
            ),
            Self::InvalidDate { text } => {
                write!(f, "“{text}” is not a date. Write it as YYYY-MM-DD, e.g. 2026-01-31.")
            }
            Self::AmbiguousDate { text } => write!(
                f,
                "“{text}” is ambiguous: the day and month could be either way round. \
                 Write it as YYYY-MM-DD, e.g. 2026-01-31."
            ),
            Self::ImpossibleDate { text } => write!(f, "“{text}” is not a valid calendar date."),
            Self::InvalidBoolean { text } => {
                write!(f, "“{text}” is not a yes/no value. Write true or false.")
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// At most 40 characters of `s`, for error messages.
pub(crate) fn excerpt(s: &str) -> String {
    const MAX: usize = 40;
    let mut out: String = s.chars().take(MAX).collect();
    if s.chars().nth(MAX).is_some() {
        out.push('…');
    }
    out
}

fn is_group_char(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}' | '\'' | '’')
}

/// Lenient number parser; see the module documentation for the exact rules.
pub(crate) fn parse_number(input: &str) -> Result<f64, ParseError> {
    let invalid = || ParseError::InvalidNumber { text: excerpt(input) };
    if input.len() > MAX_SCALAR_INPUT {
        return Err(invalid());
    }
    let (body, negative) = strip_number_affixes(input.trim()).ok_or_else(invalid)?;
    let decimal = decimal_text(body).map_err(|err| match err {
        NumberError::Malformed => invalid(),
        NumberError::Ambiguous => ParseError::AmbiguousNumber { text: excerpt(input) },
        NumberError::OutOfRange => ParseError::NumberOutOfRange { text: excerpt(input) },
    })?;
    let value: f64 = decimal.parse().map_err(|_| invalid())?;
    if !value.is_finite() {
        return Err(invalid());
    }
    Ok(if value == 0.0 {
        0.0
    } else if negative {
        -value
    } else {
        value
    })
}

/// Removes currency marks and the sign around a number. Returns the bare
/// digits-and-separators body and whether the number is negative, or `None`
/// for malformed affixes (two signs, unbalanced parentheses, or any text
/// that is not a currency symbol, ISO 4217 code or listed local currency
/// abbreviation — see [`crate::currency`]).
fn strip_number_affixes(s: &str) -> Option<(&str, bool)> {
    let mut rest = s;
    let mut minus = 0u8;
    let mut open_paren = false;
    let mut close_paren = false;
    // Leading affixes.
    loop {
        let trimmed = rest.trim_start();
        if let Some(len) = leading_symbol(trimmed) {
            rest = &trimmed[len..];
            continue;
        }
        let mut chars = trimmed.chars();
        match chars.next()? {
            '-' | '−' => minus += 1,
            '+' => {}
            '(' if !open_paren => open_paren = true,
            c if c.is_alphabetic() => {
                let letters = trimmed.find(|c: char| !c.is_alphabetic()).unwrap_or(trimmed.len());
                if !is_currency_word(&trimmed[..letters]) {
                    return None;
                }
                let after = &trimmed[letters..];
                rest = after.strip_prefix('.').unwrap_or(after);
                continue;
            }
            _ => {
                rest = trimmed;
                break;
            }
        }
        rest = chars.as_str();
    }
    // Trailing affixes.
    loop {
        let trimmed = rest.trim_end();
        if let Some(len) = trailing_symbol(trimmed) {
            rest = &trimmed[..trimmed.len() - len];
            continue;
        }
        let mut chars = trimmed.chars();
        match chars.next_back()? {
            '-' | '−' => minus += 1,
            ')' if !close_paren => close_paren = true,
            c if c == '.' || c.is_alphabetic() => {
                let without_dot = trimmed.strip_suffix('.').unwrap_or(trimmed);
                let start = without_dot
                    .char_indices()
                    .rev()
                    .take_while(|(_, c)| c.is_alphabetic())
                    .last()
                    .map(|(i, _)| i)?;
                if !is_currency_word(&without_dot[start..]) {
                    return None;
                }
                rest = &without_dot[..start];
                continue;
            }
            _ => {
                rest = trimmed;
                break;
            }
        }
        rest = chars.as_str();
    }
    if open_paren != close_paren || minus + u8::from(open_paren) > 1 {
        return None;
    }
    Some((rest, minus == 1 || open_paren))
}

/// Why a number body was rejected.
enum NumberError {
    Malformed,
    Ambiguous,
    OutOfRange,
}

/// Turns a number body (digits and separators only) into a plain decimal
/// string.
fn decimal_text(body: &str) -> Result<String, NumberError> {
    if body.is_empty()
        || !body.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',' || is_group_char(c))
    {
        return Err(NumberError::Malformed);
    }
    let dots = body.matches('.').count();
    let commas = body.matches(',').count();
    let has_group_chars = body.chars().any(is_group_char);
    let decimal_sep = match (dots, commas) {
        (0, 0) => None,
        (_, 0) if dots > 1 => None,
        (0, _) if commas > 1 => None,
        (1, 0) => Some('.'),
        (0, 1) => {
            let (int, frac) = body.split_once(',').ok_or(NumberError::Malformed)?;
            let int_digits = int.chars().filter(char::is_ascii_digit).count();
            let looks_grouped = !has_group_chars
                && frac.len() == 3
                && (1..=3).contains(&int_digits)
                && !int.starts_with('0');
            if looks_grouped {
                return Err(NumberError::Ambiguous);
            }
            Some(',')
        }
        _ => {
            let last = body.rfind(['.', ',']).ok_or(NumberError::Malformed)?;
            let sep = if body[last..].starts_with('.') { '.' } else { ',' };
            if body.matches(sep).count() != 1 {
                return Err(NumberError::Malformed);
            }
            Some(sep)
        }
    };
    let (int, frac) = match decimal_sep {
        Some(sep) => body.split_once(sep).ok_or(NumberError::Malformed)?,
        None => (body, ""),
    };
    if decimal_sep.is_some() && (frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit())) {
        return Err(NumberError::Malformed);
    }
    let int_digits = grouped_integer_digits(int).ok_or(NumberError::Malformed)?;
    if int_digits.is_empty() && frac.is_empty() {
        return Err(NumberError::Malformed);
    }
    if !within_limits(&int_digits, frac) {
        return Err(NumberError::OutOfRange);
    }
    let mut out = if int_digits.is_empty() { "0".to_owned() } else { int_digits };
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Ok(out)
}

/// Validates the integer part: either plain digits, or groups separated by
/// `.`/`,`/spaces/apostrophes where the first group has 1–3 digits and every
/// other group exactly 3. Returns the digits.
fn grouped_integer_digits(int: &str) -> Option<String> {
    let groups: Vec<&str> = int.split(|c: char| c == '.' || c == ',' || is_group_char(c)).collect();
    if groups.len() > 1 {
        let (first, rest) = groups.split_first()?;
        if first.is_empty() || first.len() > 3 || rest.iter().any(|g| g.len() != 3) {
            return None;
        }
    }
    let digits: String = groups.concat();
    digits.bytes().all(|b| b.is_ascii_digit()).then_some(digits)
}

/// Lenient date parser; see the module documentation for the exact rules.
pub(crate) fn parse_date(input: &str) -> Result<Date, ParseError> {
    let invalid = || ParseError::InvalidDate { text: excerpt(input) };
    if input.len() > MAX_SCALAR_INPUT {
        return Err(invalid());
    }
    if let Some(result) = parse_iso_date(input) {
        return result;
    }
    let mut numbers: Vec<&str> = Vec::new();
    let mut month_name = None;
    let mut separators = String::new();
    let mut rest = input;
    while let Some(c) = rest.chars().next() {
        if c.is_ascii_digit() {
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            numbers.push(&rest[..end]);
            rest = &rest[end..];
        } else if c.is_alphabetic() {
            let end = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
            let word = fold(&rest[..end]);
            rest = &rest[end..];
            let ordinal_suffix = matches!(word.as_str(), "st" | "nd" | "rd" | "th");
            if ordinal_suffix || matches!(word.as_str(), "de" | "del" | "of") {
                continue;
            }
            let month = month_number(&word).ok_or_else(invalid)?;
            if month_name.replace(month).is_some() {
                return Err(invalid());
            }
        } else if matches!(c, '-' | '/' | '.' | ',' | ' ' | '\u{a0}') {
            if c != ' ' && c != '\u{a0}' {
                separators.push(c);
            }
            rest = &rest[c.len_utf8()..];
        } else {
            return Err(invalid());
        }
    }
    let impossible = || ParseError::ImpossibleDate { text: excerpt(input) };
    let num = |s: &str| s.parse::<u16>().ok();
    if let Some(month) = month_name {
        let [a, b] = numbers.as_slice() else { return Err(invalid()) };
        let (day, year) = match (a.len(), b.len()) {
            (1 | 2, 4) => (a, b),
            (4, 1 | 2) => (b, a),
            _ => return Err(invalid()),
        };
        let (day, year) = (num(day).ok_or_else(invalid)?, num(year).ok_or_else(invalid)?);
        let day = u8::try_from(day).map_err(|_| impossible())?;
        return Date::new(year, month, day).ok_or_else(impossible);
    }
    let [a, b, c] = numbers.as_slice() else { return Err(invalid()) };
    let mut found = separators.chars();
    let (Some(sep), Some(second), None) = (found.next(), found.next(), found.next()) else {
        return Err(invalid());
    };
    if sep != second || sep == ',' {
        return Err(invalid());
    }
    let short = |s: &str| (1..=2).contains(&s.len());
    let (year, month, day) = if a.len() == 4 && short(b) && short(c) {
        (a, b, c)
    } else if c.len() == 4 && short(a) && short(b) {
        let (first, second) = (num(a).ok_or_else(invalid)?, num(b).ok_or_else(invalid)?);
        if sep == '.' || first > 12 || first == second {
            (c, b, a)
        } else if second > 12 {
            (c, a, b)
        } else {
            return Err(ParseError::AmbiguousDate { text: excerpt(input) });
        }
    } else {
        return Err(invalid());
    };
    let year = num(year).ok_or_else(invalid)?;
    let month = num(month).and_then(|m| u8::try_from(m).ok()).ok_or_else(invalid)?;
    let day = num(day).and_then(|d| u8::try_from(d).ok()).ok_or_else(invalid)?;
    Date::new(year, month, day).ok_or_else(impossible)
}

/// Lenient boolean parser; see the module documentation for the accepted
/// words.
pub(crate) fn parse_bool(input: &str) -> Result<bool, ParseError> {
    let folded = fold(input.trim().trim_end_matches('.'));
    match folded.as_str() {
        "true" | "yes" | "y" | "1" | "x" | "✓" | "✔" | "ja" | "j" | "wahr" | "oui" | "vrai"
        | "si" | "verdadero" | "vero" | "waar" | "sim" | "verdadeiro" | "evet" | "dogru" => {
            Ok(true)
        }
        "false" | "no" | "n" | "0" | "nein" | "falsch" | "non" | "faux" | "falso" | "nee"
        | "onwaar" | "nao" | "hayir" | "yanlis" => Ok(false),
        _ => Err(ParseError::InvalidBoolean { text: excerpt(input) }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::float_cmp, reason = "tests")]

    use super::*;

    fn date(y: u16, m: u8, d: u8) -> Date {
        Date::new(y, m, d).unwrap()
    }

    #[test]
    fn date_validation() {
        assert!(Date::new(2024, 2, 29).is_some());
        assert!(Date::new(2026, 2, 29).is_none());
        assert!(Date::new(1900, 2, 29).is_none());
        assert!(Date::new(2000, 2, 29).is_some());
        assert!(Date::new(2026, 4, 31).is_none());
        assert!(Date::new(2026, 13, 1).is_none());
        assert!(Date::new(2026, 0, 1).is_none());
        assert!(Date::new(0, 1, 1).is_none());
        assert!(Date::new(10000, 1, 1).is_none());
        let d = date(987, 3, 4);
        assert_eq!((d.year(), d.month(), d.day()), (987, 3, 4));
        assert_eq!(d.to_string(), "0987-03-04");
        assert_eq!("0987-03-04".parse::<Date>(), Ok(d));
        assert!("2026-1-31".parse::<Date>().is_err());
        assert!(matches!("2026-02-30".parse::<Date>(), Err(ParseError::ImpossibleDate { .. })));
        assert!(date(2025, 12, 31) < date(2026, 1, 1));
    }

    #[test]
    fn canonical_forms() {
        assert_eq!(canonical(&Value::Null), "");
        assert_eq!(canonical(&Value::Number(1234.5)), "1234.5");
        assert_eq!(canonical(&Value::Number(-0.0)), "0");
        assert_eq!(canonical(&Value::Number(1e21)), "1000000000000000000000");
        assert_eq!(canonical(&Value::Number(0.1 + 0.2)), "0.30000000000000004");
        assert_eq!(canonical(&Value::Bool(true)), "true");
        assert_eq!(canonical(&Value::Date(date(2026, 1, 31))), "2026-01-31");
        assert_eq!(canonical(&Value::Text(" x ".into())), " x ");
    }

    #[test]
    fn numbers_accepted() {
        let cases: &[(&str, f64)] = &[
            ("1234.5", 1234.5),
            ("-0.25", -0.25),
            ("0", 0.0),
            ("-0", 0.0),
            ("1.234,50", 1234.5),
            ("1,234.50", 1234.5),
            ("1 234,50", 1234.5),
            ("1\u{a0}234,50", 1234.5),
            ("1\u{202f}234.5", 1234.5),
            ("1'234.50", 1234.5),
            ("1’234.50", 1234.5),
            ("1.234.567", 1_234_567.0),
            ("1,234,567.89", 1_234_567.89),
            ("1.234", 1.234),
            ("123.456", 123.456),
            ("1,5", 1.5),
            ("0,125", 0.125),
            ("1234,567", 1234.567),
            ("1 234", 1234.0),
            (",5", 0.5),
            ("€ 1.234,50", 1234.5),
            ("1.234,50 €", 1234.5),
            ("$1,234.50", 1234.5),
            ("-$12.00", -12.0),
            ("$-12.00", -12.0),
            ("EUR 99", 99.0),
            ("99 EUR", 99.0),
            ("1.234,50 TL", 1234.5),
            ("CHF 1'234.50", 1234.5),
            ("12 Fr.", 12.0),
            ("(1,234.50)", -1234.5),
            ("50,00-", -50.0),
            ("−7", -7.0),
            ("+7", 7.0),
            ("1234567890123", 1_234_567_890_123.0),
            ("9999999999999.99", 9_999_999_999_999.99),
            ("999999999.999999", 999_999_999.999_999),
            ("0.000001", 0.000_001),
            ("1.50000000", 1.5),
            ("0001", 1.0),
            ("5 eur", 5.0),
            ("try 5", 5.0),
            ("US$ 5", 5.0),
            ("5 руб.", 5.0),
            ("1 234,50 zł", 1234.5),
            ("Kč 100", 100.0),
            ("100 Ft", 100.0),
            ("5 Rs.", 5.0),
            ("12 Euro", 12.0),
            ("kr 1.000,00", 1000.0),
        ];
        for &(text, expected) in cases {
            assert_eq!(parse_canonical(Kind::Number, text), Ok(Value::Number(expected)), "{text}");
        }
    }

    #[test]
    fn numbers_rejected() {
        let invalid = [
            "abc",
            "1e3",
            "19%",
            "1.2.3,4,5",
            "1,23,456",
            "12.34.5",
            "1..2",
            "1.",
            "1,",
            "--1",
            "(1",
            "-(1)",
            "1 2",
            "12 34,5",
            "EUROS5X",
            "five",
            "1/2",
            "1.5k",
            "12 Mio",
            "1,5 Mio. €",
            "1.234 bn",
            "No. 5",
            "x 3",
            "5e",
            "5 Eur",
            "5 ABC",
            "3 pcs",
            "10 km",
            "1.234,5.6",
            "€",
            "()",
            "0x10",
            "1_000",
            "١٢",
        ];
        for text in invalid {
            assert!(
                matches!(
                    parse_canonical(Kind::Number, text),
                    Err(ParseError::InvalidNumber { .. })
                ),
                "{text}: {:?}",
                parse_canonical(Kind::Number, text)
            );
        }
        for text in [
            "12345678901234",
            "99999999999999.99",
            "1.1234567",
            "1234567890.123456",
            "1234567890123456789012",
        ] {
            assert!(
                matches!(
                    parse_canonical(Kind::Number, text),
                    Err(ParseError::NumberOutOfRange { .. })
                ),
                "{text}: {:?}",
                parse_canonical(Kind::Number, text)
            );
        }
        for text in ["1,234", "12,345", "-999,000", "€ 1,234"] {
            assert!(
                matches!(
                    parse_canonical(Kind::Number, text),
                    Err(ParseError::AmbiguousNumber { .. })
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn dates_accepted() {
        let cases: &[(&str, (u16, u8, u8))] = &[
            ("2026-01-31", (2026, 1, 31)),
            ("2026/01/31", (2026, 1, 31)),
            ("2026.1.31", (2026, 1, 31)),
            ("31.01.2026", (2026, 1, 31)),
            ("01.02.2026", (2026, 2, 1)),
            ("31. 1. 2026", (2026, 1, 31)),
            ("31/01/2026", (2026, 1, 31)),
            ("01/31/2026", (2026, 1, 31)),
            ("31-01-2026", (2026, 1, 31)),
            ("05/05/2026", (2026, 5, 5)),
            ("31 January 2026", (2026, 1, 31)),
            ("January 31, 2026", (2026, 1, 31)),
            ("Jan 31st, 2026", (2026, 1, 31)),
            ("31. März 2026", (2026, 3, 31)),
            ("31 de enero de 2026", (2026, 1, 31)),
            ("31 Ocak 2026", (2026, 1, 31)),
            ("29 Şubat 2024", (2024, 2, 29)),
            ("2026 août 15", (2026, 8, 15)),
        ];
        for &(text, (y, m, d)) in cases {
            assert_eq!(parse_canonical(Kind::Date, text), Ok(Value::Date(date(y, m, d))), "{text}");
        }
    }

    #[test]
    fn dates_rejected() {
        for text in ["01/02/2026", "03-04-2026"] {
            assert!(
                matches!(parse_canonical(Kind::Date, text), Err(ParseError::AmbiguousDate { .. })),
                "{text}"
            );
        }
        for text in ["2026-02-30", "31.04.2026", "30 February 2026", "2026-13-01"] {
            assert!(
                matches!(parse_canonical(Kind::Date, text), Err(ParseError::ImpossibleDate { .. })),
                "{text}: {:?}",
                parse_canonical(Kind::Date, text)
            );
        }
        for text in [
            "31.01.26",
            "2026",
            "tomorrow",
            "Monday 31 January 2026",
            "31/01-2026",
            "31,01,2026",
            "20260131",
            "31 Jan",
            "Jan Feb 2026",
            "1er janvier 2026x",
            "2026-01-31T10:00",
            "13/13/2026",
        ] {
            assert!(
                matches!(
                    parse_canonical(Kind::Date, text),
                    Err(ParseError::InvalidDate { .. } | ParseError::ImpossibleDate { .. })
                ),
                "{text}: {:?}",
                parse_canonical(Kind::Date, text)
            );
        }
    }

    #[test]
    fn booleans() {
        for text in [
            "true", "Yes", "Y", "1", "x", "✓", "Ja", "oui", "Sí", "vero", "waar", "sim", "Evet",
            "DOĞRU",
        ] {
            assert_eq!(parse_canonical(Kind::Boolean, text), Ok(Value::Bool(true)), "{text}");
        }
        for text in [
            "false", "No", "n", "0", "Nein", "non", "faux", "falso", "nee", "não", "Hayır",
            "yanlış",
        ] {
            assert_eq!(parse_canonical(Kind::Boolean, text), Ok(Value::Bool(false)), "{text}");
        }
        for text in ["maybe", "paid", "2"] {
            assert!(matches!(
                parse_canonical(Kind::Boolean, text),
                Err(ParseError::InvalidBoolean { .. })
            ));
        }
    }

    #[test]
    fn text_and_any() {
        assert_eq!(parse_canonical(Kind::Text, "  a  b "), Ok(Value::Text("a  b".into())));
        assert_eq!(parse_canonical(Kind::Text, " \t "), Ok(Value::Null));
        assert_eq!(parse_canonical(Kind::Number, ""), Ok(Value::Null));
        assert_eq!(parse_canonical(Kind::Any, "true"), Ok(Value::Bool(true)));
        assert_eq!(parse_canonical(Kind::Any, "2026-01-31"), Ok(Value::Date(date(2026, 1, 31))));
        assert_eq!(parse_canonical(Kind::Any, "-12.5"), Ok(Value::Number(-12.5)));
        for text in
            ["007", "1.234,5", "Yes", "2026-02-30", "1e3", "12.", "12345678901234", "1.1234567"]
        {
            assert_eq!(parse_canonical(Kind::Any, text), Ok(Value::Text(text.into())), "{text}");
        }
    }

    #[test]
    fn canonical_round_trips() {
        let values = [
            (Kind::Number, Value::Number(1234.5)),
            (Kind::Number, Value::Number(-0.001)),
            (Kind::Number, Value::Number(123.456)),
            (Kind::Number, Value::Number(9_999_999_999_999.99)),
            (Kind::Number, Value::Number(-1_234_567_890_123.0)),
            (Kind::Number, Value::Number(0.000_001)),
            (Kind::Any, Value::Number(999_999_999.999_999)),
            (Kind::Date, Value::Date(date(2026, 1, 31))),
            (Kind::Date, Value::Date(date(1, 1, 1))),
            (Kind::Boolean, Value::Bool(false)),
            (Kind::Text, Value::Text("INV-1".into())),
            (Kind::Any, Value::Number(42.0)),
            (Kind::Any, Value::Text("A-1".into())),
            (Kind::Any, Value::Date(date(2026, 2, 28))),
            (Kind::Any, Value::Bool(true)),
            (Kind::Text, Value::Null),
            (Kind::Any, Value::Null),
        ];
        for (kind, value) in values {
            assert_eq!(parse_canonical(kind, &canonical(&value)), Ok(value.clone()), "{value:?}");
        }
    }

    #[test]
    fn written_digits_survive_f64() {
        // The extremes of the digit limits: text → f64 → canonical gives back
        // exactly the written digits.
        for text in [
            "9999999999999.99",
            "-9999999999999.99",
            "1000000000000.01",
            "999999999.999999",
            "100000000.000001",
            "0.000001",
            "0.999999",
            "123456789.123456",
            "4503599627370.49",
            "8765432109876.54",
        ] {
            let value = parse_canonical(Kind::Number, text).unwrap();
            assert_eq!(canonical(&value), text, "{text}");
            assert_eq!(plain_decimal(text).map(Value::Number), Some(value));
        }
    }

    #[test]
    fn round_trip_domain_is_explicit() {
        // Outside the domain: rejected as numbers, kept as text by `Any`.
        for value in [1e-63, 1e20, 0.1 + 0.2] {
            let text = canonical(&Value::Number(value));
            assert!(parse_canonical(Kind::Number, &text).is_err(), "{text}");
            assert_eq!(parse_canonical(Kind::Any, &text), Ok(Value::Text(text.clone())));
        }
    }

    #[test]
    fn plain_decimal_literals() {
        assert_eq!(plain_decimal("-0"), Some(0.0));
        assert_eq!(plain_decimal("12.5"), Some(12.5));
        for bad in
            ["01", "1.", ".5", "+1", "1e3", "1E3", "", "-", "1.2.3", "12345678901234", "1e300"]
        {
            assert_eq!(plain_decimal(bad), None, "{bad}");
        }
    }

    #[test]
    fn error_messages_are_presentable() {
        let err = parse_canonical(Kind::Number, "1,234").unwrap_err();
        assert!(err.to_string().contains("“1,234” is ambiguous"));
        let long = "x".repeat(100);
        let err = parse_canonical(Kind::Date, &long).unwrap_err();
        assert!(err.to_string().chars().count() < 120);
    }
}
