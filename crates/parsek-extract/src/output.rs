//! Parsing and validation of the model's answer.
//!
//! The grammar makes a conforming generator's output structurally valid, but
//! this module does not rely on it: a generator may ignore the grammar, stop
//! at the token limit, or wrap its answer in prose. Parsing is strict JSON,
//! applied to the whole text or, failing that, to the outermost JSON object
//! or array in it; a truncated answer is salvaged row by row. Every value is
//! then validated against its column's kind; problems never abort the
//! extraction but turn the value into `Null` with a [`Warning`].

use std::collections::HashMap;

use crate::error::{Error, Warning, WarningKind};
use crate::grammar::MAX_REPETITION;
use crate::json::{self, Json};
use crate::layout::{ISSUER_KEY, MAX_PARTY_CHARS, RECIPIENT_KEY, layout};
use crate::parties::Parties;
use crate::schema::{Granularity, Schema};
use crate::text::fold;
use crate::value::{
    Date, Kind, MAX_FRACTION_DIGITS, MAX_INTEGER_DIGITS, MAX_SIGNIFICANT_DIGITS, ParseError, Value,
    excerpt, parse_any_strict, parse_bool, parse_date, parse_number, plain_decimal,
};
use crate::{Options, Record};

/// Earliest plausible document year.
pub(crate) const EARLIEST_PLAUSIBLE_YEAR: u16 = 1990;
/// How many years after the latest year printed in the document a date may
/// lie and still be plausible (due dates, service periods).
pub(crate) const PLAUSIBLE_YEARS_AHEAD: u16 = 2;

/// One row object of the model's answer: its members in order.
type RawRow = Vec<(String, Json)>;

/// Rows of the model's answer, before validation.
#[derive(Debug)]
pub(crate) struct RawRows {
    pub(crate) rows: Vec<RawRow>,
    pub(crate) warnings: Vec<Warning>,
}

/// Parses the model's answer into row objects.
///
/// # Errors
///
/// [`Error::InvalidOutput`] when the text contains no usable JSON, or when a
/// truncated answer does not contain a single complete row.
pub(crate) fn parse(text: &str, truncated: bool) -> Result<RawRows, Error> {
    match parse_json(text) {
        Ok(json) => rows_from_json(json),
        Err(_) if truncated => {
            let rows = salvage(text);
            if rows.is_empty() {
                return Err(Error::InvalidOutput(
                    "the answer was cut off before the first row was complete. Choose a model \
                     with a larger context or reduce the number of columns."
                        .to_owned(),
                ));
            }
            let message = format!(
                "The model's answer was cut off by the output limit; only the first {} complete \
                 row(s) were kept and further rows may be missing.",
                rows.len()
            );
            Ok(RawRows {
                rows,
                warnings: vec![Warning {
                    kind: WarningKind::OutputTruncated,
                    record: None,
                    field: None,
                    message,
                }],
            })
        }
        Err(err) => Err(Error::InvalidOutput(format!("it is not valid JSON ({err})."))),
    }
}

/// Parses the whole text, or else the outermost `{…}` span in it, or else
/// the outermost `[…]` span (for answers wrapped in prose or code fences).
fn parse_json(text: &str) -> Result<Json, json::JsonError> {
    let whole = json::parse(text);
    if whole.is_ok() {
        return whole;
    }
    for (open, close) in [('{', '}'), ('[', ']')] {
        if let (Some(start), Some(end)) = (text.find(open), text.rfind(close))
            && start < end
            && let Ok(json) = json::parse(&text[start..=end])
        {
            return Ok(json);
        }
    }
    whole
}

fn rows_from_json(json: Json) -> Result<RawRows, Error> {
    let items = match json {
        Json::Object(mut members) => match members.iter().position(|(key, _)| key == "rows") {
            Some(index) => match members.swap_remove(index).1 {
                Json::Array(items) => items,
                _ => return Err(Error::InvalidOutput("“rows” is not a list.".to_owned())),
            },
            None => vec![Json::Object(members)],
        },
        Json::Array(items) => items,
        _ => return Err(Error::InvalidOutput("it is not a JSON object.".to_owned())),
    };
    let total = items.len();
    let rows: Vec<RawRow> = items
        .into_iter()
        .filter_map(|item| match item {
            Json::Object(row) => Some(row),
            _ => None,
        })
        .collect();
    let mut warnings = Vec::new();
    if rows.len() < total {
        warnings.push(Warning {
            kind: WarningKind::EmptyRecordDropped,
            record: None,
            field: None,
            message: format!(
                "{} entries of the model's answer were not rows and were ignored.",
                total - rows.len()
            ),
        });
    }
    Ok(RawRows { rows, warnings })
}

/// The complete row objects inside the first JSON array of `text`.
fn salvage(text: &str) -> Vec<RawRow> {
    let Some(start) = text.find('[') else { return Vec::new() };
    json::array_prefix(text, start)
        .into_iter()
        .filter_map(|item| match item {
            Json::Object(row) => Some(row),
            _ => None,
        })
        .collect()
}

/// Context for validating one extraction.
pub(crate) struct Validator<'a> {
    pub(crate) schema: &'a Schema,
    pub(crate) keys: &'a [String],
    pub(crate) granularity: Granularity,
    pub(crate) options: &'a Options,
    /// Latest plausible year printed in the document, if any.
    pub(crate) latest_year: Option<u16>,
    /// Longest text per field, in characters.
    caps: Vec<usize>,
}

/// What validation produced.
#[derive(Debug)]
pub(crate) struct Validated {
    pub(crate) records: Vec<Record>,
    /// The document's parties per record (empty when not asked for).
    pub(crate) parties: Vec<Parties>,
    pub(crate) warnings: Vec<Warning>,
}

/// One value-level problem, before the record index is known.
struct Issue {
    kind: WarningKind,
    field: usize,
    message: String,
}

impl<'a> Validator<'a> {
    /// A validator for `schema` (the effective schema) and its `keys`.
    pub(crate) fn new(
        schema: &'a Schema,
        keys: &'a [String],
        granularity: Granularity,
        options: &'a Options,
        latest_year: Option<u16>,
    ) -> Self {
        let caps = layout(schema, options).columns.iter().map(|c| c.max_chars).collect();
        Self { schema, keys, granularity, options, latest_year, caps }
    }

    /// Validates and normalises the rows. Record indices in warnings refer
    /// to the returned records.
    pub(crate) fn validate(&self, raw: RawRows) -> Validated {
        let mut warnings = raw.warnings;
        let exact: HashMap<&str, usize> =
            self.keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        let mut loose: HashMap<String, Option<usize>> = HashMap::new();
        for (i, key) in self.keys.iter().enumerate() {
            loose.entry(loose_key(key)).and_modify(|slot| *slot = None).or_insert(Some(i));
        }
        let mut records: Vec<Record> = Vec::new();
        let mut parties: Vec<Parties> = Vec::new();
        let mut dropped = 0;
        let mut excess = 0;
        let limit = match self.granularity {
            Granularity::PerLineItem => self.options.max_records.clamp(1, MAX_REPETITION),
            Granularity::PerDocument | Granularity::Auto => 1,
        };
        for row in raw.rows {
            let (values, party, mut issues) = self.convert_row(row, &exact, &loose);
            if values.iter().all(Value::is_null) && party == Parties::default() {
                dropped += 1;
                continue;
            }
            if records.len() == limit {
                excess += 1;
                continue;
            }
            let record = records.len();
            issues.sort_by_key(|issue| issue.field);
            warnings.extend(issues.into_iter().map(|issue| Warning {
                kind: issue.kind,
                record: Some(record),
                field: Some(issue.field),
                message: self.located(record, issue.field, &issue.message),
            }));
            records.push(Record { values });
            parties.push(party);
        }
        if dropped > 0 {
            warnings.push(Warning {
                kind: WarningKind::EmptyRecordDropped,
                record: None,
                field: None,
                message: format!("{dropped} row(s) without any value were left out."),
            });
        }
        if excess > 0 {
            let message = if limit == 1 {
                format!(
                    "The model returned {} rows for a one-row-per-document sheet; only the first \
                     was kept.",
                    excess + 1
                )
            } else {
                format!("Only the first {limit} rows were kept; {excess} more were left out.")
            };
            warnings.push(Warning {
                kind: WarningKind::TooManyRecords,
                record: None,
                field: None,
                message,
            });
        }
        Validated { records, parties, warnings }
    }

    /// Converts one row object. Per field, the member supplying its value is
    /// the first one under the exact key or, without one, the first loose
    /// match (case, accents, spaces and punctuation ignored); additional
    /// members for the same field are reported.
    fn convert_row(
        &self,
        row: RawRow,
        exact: &HashMap<&str, usize>,
        loose: &HashMap<String, Option<usize>>,
    ) -> (Vec<Value>, Parties, Vec<Issue>) {
        let mut party = Parties::default();
        let mut chosen: Vec<Option<(usize, bool)>> = vec![None; self.keys.len()];
        let mut others = vec![0usize; self.keys.len()];
        for (position, (key, json)) in row.iter().enumerate() {
            let slot = match key.as_str() {
                ISSUER_KEY => Some(&mut party.issuer),
                RECIPIENT_KEY => Some(&mut party.recipient),
                _ => None,
            };
            if let Some(slot) = slot {
                if slot.is_none()
                    && let Json::String(name) = json
                    && let Some(name) = clean_text(name)
                {
                    *slot = Some(name.chars().take(MAX_PARTY_CHARS).collect());
                }
                continue;
            }
            let matched = match exact.get(key.as_str()) {
                Some(&index) => Some((index, true)),
                None => loose.get(&loose_key(key)).copied().flatten().map(|index| (index, false)),
            };
            let Some((index, is_exact)) = matched else { continue };
            let (Some(slot), Some(count)) = (chosen.get_mut(index), others.get_mut(index)) else {
                continue;
            };
            match slot {
                None => *slot = Some((position, is_exact)),
                Some((_, false)) if is_exact => {
                    *slot = Some((position, true));
                    *count += 1;
                }
                Some(_) => *count += 1,
            }
        }
        let mut members: Vec<Option<Json>> = row.into_iter().map(|(_, json)| Some(json)).collect();
        let mut values = vec![Value::Null; self.keys.len()];
        let mut issues = Vec::new();
        for (index, (slot, value)) in chosen.iter().zip(values.iter_mut()).enumerate() {
            let Some((position, is_exact)) = *slot else { continue };
            let json = members.get_mut(position).and_then(Option::take).unwrap_or(Json::Null);
            *value = self.convert(index, json, &mut issues);
            let duplicates = others.get(index).copied().unwrap_or(0);
            if duplicates > 0 {
                let which = if is_exact {
                    "the first one under the exact column name"
                } else {
                    "the first"
                };
                issues.push(Issue {
                    kind: WarningKind::InvalidValue,
                    field: index,
                    message: format!(
                        "the model returned {} values for this column; {which} was used.",
                        duplicates + 1
                    ),
                });
            }
        }
        (values, party, issues)
    }

    /// Prefixes a value message with its location.
    pub(crate) fn located(&self, record: usize, field: usize, message: &str) -> String {
        let key = self.keys.get(field).map_or("", String::as_str);
        if self.granularity == Granularity::PerLineItem {
            format!("Row {}, “{key}”: {message}", record + 1)
        } else {
            format!("“{key}”: {message}")
        }
    }

    fn convert(&self, field: usize, json: Json, issues: &mut Vec<Issue>) -> Value {
        let Some(kind) = self.schema.fields.get(field).map(|f| f.kind) else { return Value::Null };
        let mut issue =
            |kind: WarningKind, message: String| issues.push(Issue { kind, field, message });
        let text = match json {
            Json::Null => return Value::Null,
            Json::Bool(b) => match kind {
                Kind::Boolean | Kind::Any => return Value::Bool(b),
                Kind::Text => b.to_string(),
                Kind::Number | Kind::Date => {
                    issue(
                        WarningKind::InvalidValue,
                        format!(
                            "the model returned “{b}”, which is not a {}; the cell was left empty.",
                            kind_noun(kind)
                        ),
                    );
                    return Value::Null;
                }
            },
            Json::Number(literal) => {
                if kind != Kind::Number {
                    // Text keeps the literal digits, `Any` converts only
                    // canonical decimals, booleans accept 1/0, dates fail.
                    literal
                } else if let Some(n) = plain_decimal(&literal) {
                    return Value::Number(n);
                } else {
                    issue(
                        WarningKind::InvalidValue,
                        format!(
                            "the model returned “{}”, which is outside the supported number \
                             format (at most {MAX_INTEGER_DIGITS} integer digits, \
                             {MAX_FRACTION_DIGITS} decimals, {MAX_SIGNIFICANT_DIGITS} digits in \
                             total, no exponent); the cell was left empty.",
                            excerpt(&literal)
                        ),
                    );
                    return Value::Null;
                }
            }
            Json::String(s) => s,
            Json::Array(_) | Json::Object(_) => {
                issue(
                    WarningKind::InvalidValue,
                    "the model returned a list or object instead of a single value; the cell was \
                     left empty."
                        .to_owned(),
                );
                return Value::Null;
            }
        };
        let Some(clean) = clean_text(&text) else { return Value::Null };
        let parsed = match kind {
            Kind::Text => return self.capped_text(field, clean, &mut issue),
            Kind::Any => {
                return match parse_any_strict(&clean) {
                    Value::Text(text) => self.capped_text(field, text, &mut issue),
                    Value::Date(date) => self.check_plausible(date, &mut issue),
                    other => other,
                };
            }
            Kind::Number => parse_number(&clean).map(Value::Number),
            Kind::Date => parse_date(&clean).map(Value::Date),
            Kind::Boolean => parse_bool(&clean).map(Value::Bool),
        };
        match parsed {
            Ok(Value::Date(date)) => self.check_plausible(date, &mut issue),
            Ok(value) => value,
            Err(err) => {
                let reason = match err {
                    ParseError::AmbiguousNumber { .. } | ParseError::AmbiguousDate { .. } => {
                        format!("which is ambiguous as a {}", kind_noun(kind))
                    }
                    ParseError::NumberOutOfRange { .. } => {
                        "which has more digits than are supported".to_owned()
                    }
                    ParseError::ImpossibleDate { .. } => {
                        "which is not a valid calendar date".to_owned()
                    }
                    _ => format!("which is not a {}", kind_noun(kind)),
                };
                issue(
                    WarningKind::InvalidValue,
                    format!(
                        "the model returned “{}”, {reason}; the cell was left empty.",
                        excerpt(&clean)
                    ),
                );
                Value::Null
            }
        }
    }

    /// `text` shortened to the field's limit (`max_text_chars_per_value`, or
    /// less for summary-type columns), with a [`WarningKind::TextTruncated`]
    /// issue when it was longer.
    fn capped_text(
        &self,
        field: usize,
        text: String,
        issue: &mut impl FnMut(WarningKind, String),
    ) -> Value {
        let max =
            self.caps.get(field).copied().unwrap_or(self.options.max_text_chars_per_value).max(1);
        Value::Text(match text.char_indices().nth(max) {
            Some((cut, _)) => {
                issue(
                    WarningKind::TextTruncated,
                    format!("the text was longer than {max} characters and was shortened."),
                );
                text[..cut].trim_end().to_owned()
            }
            None => text,
        })
    }

    /// Keeps the date and adds an [`WarningKind::ImplausibleDate`] issue when
    /// it lies before 1990 or more than two years after the latest year
    /// printed in the document.
    fn check_plausible(&self, date: Date, issue: &mut impl FnMut(WarningKind, String)) -> Value {
        let too_late =
            self.latest_year.is_some_and(|latest| date.year() > latest + PLAUSIBLE_YEARS_AHEAD);
        if date.year() < EARLIEST_PLAUSIBLE_YEAR || too_late {
            issue(
                WarningKind::ImplausibleDate,
                format!("{date} is an unlikely date for this document; please check it."),
            );
        }
        Value::Date(date)
    }
}

fn kind_noun(kind: Kind) -> &'static str {
    match kind {
        Kind::Number => "number",
        Kind::Date => "date",
        Kind::Boolean => "yes/no value",
        Kind::Text | Kind::Any => "value",
    }
}

/// Folded key without whitespace or punctuation, for matching keys a
/// generator without grammar wrote slightly differently.
fn loose_key(key: &str) -> String {
    fold(key).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Removes control and invisible characters, collapses whitespace (line
/// breaks included) to single spaces and trims. Returns `None` for empty
/// text and for placeholders meaning "no value" (`null`, `N/A`, `-`, …).
pub(crate) fn clean_text(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    for word in text.split(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}')) {
        if !word.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    (!out.is_empty() && !is_placeholder(&out)).then_some(out)
}

fn is_placeholder(text: &str) -> bool {
    if text.chars().count() > 24 {
        return false;
    }
    let folded = fold(text.trim_end_matches('.'));
    matches!(
        folded.as_str(),
        "null"
            | "none"
            | "nil"
            | "nan"
            | "n/a"
            | "na"
            | "n.a"
            | "n.v"
            | "k.a"
            | "-"
            | "--"
            | "---"
            | "—"
            | "–"
            | "?"
            | "unknown"
            | "not available"
            | "not applicable"
            | "not stated"
            | "not specified"
            | "nicht angegeben"
            | "keine angabe"
            | "non specifie"
            | "non disponible"
            | "no disponible"
            | "no especificado"
            | "non disponibile"
            | "niet beschikbaar"
            | "nao informado"
            | "yok"
            | "belirtilmemis"
            | "bilinmiyor"
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::canonical;
    use crate::schema::{Field, column_keys};

    fn schema() -> Schema {
        Schema {
            fields: vec![
                Field::new("Date", Kind::Date),
                Field::new("Number", Kind::Text),
                Field::new("Total", Kind::Number),
                Field::new("Paid", Kind::Boolean),
                Field::new("Misc", Kind::Any),
            ],
            granularity: Granularity::PerLineItem,
        }
    }

    fn validate(
        text: &str,
        truncated: bool,
        options: &Options,
    ) -> Result<(Vec<Record>, Vec<Warning>), Error> {
        let schema = schema();
        let keys = column_keys(&schema);
        let raw = parse(text, truncated)?;
        let v = Validator::new(&schema, &keys, Granularity::PerLineItem, options, Some(2026));
        let validated = v.validate(raw);
        Ok((validated.records, validated.warnings))
    }

    fn date(y: u16, m: u8, d: u8) -> Value {
        Value::Date(Date::new(y, m, d).unwrap())
    }

    #[test]
    fn parses_strict_and_wrapped_json() {
        let row = r#"{"Date":"2026-01-31","Number":"A-1","Total":12.5,"Paid":true,"Misc":null}"#;
        for text in [
            format!("{{\"rows\":[{row}]}}"),
            format!("Here you go:\n```json\n{{\"rows\":[{row}]}}\n```\nAnything else?"),
            format!("Rows [1]:\n[{row}]\nDone."),
            format!("[{row}]"),
            row.to_owned(),
        ] {
            let (records, warnings) = validate(&text, false, &Options::default()).unwrap();
            assert_eq!(records.len(), 1, "{text}");
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(
                records[0].values,
                [
                    date(2026, 1, 31),
                    Value::Text("A-1".into()),
                    Value::Number(12.5),
                    Value::Bool(true),
                    Value::Null
                ]
            );
        }
    }

    #[test]
    fn invalid_json_is_an_error() {
        for text in ["", "no json here", "{\"rows\": [", "{\"rows\": 5}", "42"] {
            assert!(
                matches!(validate(text, false, &Options::default()), Err(Error::InvalidOutput(_))),
                "{text}"
            );
        }
    }

    #[test]
    fn truncated_output_is_salvaged() {
        let text = r#"{"rows":[{"Number":"A{1}","Total":1},{"Number":"B\"]}","Total":2},{"Number":"C","To"#;
        let (records, warnings) = validate(text, true, &Options::default()).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].values[1], Value::Text("B\"]}".into()));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, WarningKind::OutputTruncated);
        let err =
            validate(r#"{"rows":[{"Number":"A","Tot"#, true, &Options::default()).unwrap_err();
        assert!(matches!(err, Error::InvalidOutput(_)));
        assert!(err.to_string().contains("cut off"));
    }

    #[test]
    fn values_are_validated_per_kind() {
        let text = r#"{"rows":[
            {"Date":"31.01.2026","Number":"  A\n  1\t","Total":"1.234,50 €","Paid":"yes","Misc":"2026-02-01"},
            {"Date":"2026-02-30","Number":"N/A","Total":"lots","Paid":"maybe","Misc":"x"},
            {"Date":"1985-01-01","Number":12,"Total":"1,234","Paid":1,"Misc":7},
            {"Date":"2031-01-01","Number":true,"Total":true,"Paid":0,"Misc":[1]},
            {"Date":null,"Number":"-","Total":null,"Paid":null,"Misc":" n/a "},
            {"date":"2026-03-01","TOTAL ":"5"}
        ]}"#;
        let (records, warnings) = validate(text, false, &Options::default()).unwrap();
        assert_eq!(records.len(), 5);
        assert_eq!(
            records[0].values,
            [
                date(2026, 1, 31),
                Value::Text("A 1".into()),
                Value::Number(1234.5),
                Value::Bool(true),
                date(2026, 2, 1)
            ]
        );
        assert_eq!(
            records[1].values,
            [Value::Null, Value::Null, Value::Null, Value::Null, Value::Text("x".into())]
        );
        assert_eq!(
            records[2].values,
            [
                date(1985, 1, 1),
                Value::Text("12".into()),
                Value::Null,
                Value::Bool(true),
                Value::Number(7.0)
            ]
        );
        assert_eq!(
            records[3].values,
            [
                date(2031, 1, 1),
                Value::Text("true".into()),
                Value::Null,
                Value::Bool(false),
                Value::Null
            ]
        );
        assert_eq!(
            records[4].values,
            [date(2026, 3, 1), Value::Null, Value::Number(5.0), Value::Null, Value::Null]
        );
        let summary: Vec<(WarningKind, Option<usize>, Option<usize>)> =
            warnings.iter().map(|w| (w.kind, w.record, w.field)).collect();
        assert_eq!(
            summary,
            [
                (WarningKind::InvalidValue, Some(1), Some(0)),
                (WarningKind::InvalidValue, Some(1), Some(2)),
                (WarningKind::InvalidValue, Some(1), Some(3)),
                (WarningKind::ImplausibleDate, Some(2), Some(0)),
                (WarningKind::InvalidValue, Some(2), Some(2)),
                (WarningKind::ImplausibleDate, Some(3), Some(0)),
                (WarningKind::InvalidValue, Some(3), Some(2)),
                (WarningKind::InvalidValue, Some(3), Some(4)),
                (WarningKind::EmptyRecordDropped, None, None),
            ]
        );
        assert_eq!(
            warnings[0].message,
            "Row 2, “Date”: the model returned “2026-02-30”, which is not a valid calendar date; the cell was left empty."
        );
        assert!(warnings[4].message.contains("ambiguous"));
        assert!(warnings[3].message.contains("1985-01-01 is an unlikely date"));
    }

    #[test]
    fn text_is_capped() {
        let options = Options { max_text_chars_per_value: 5, ..Options::default() };
        let (records, warnings) =
            validate(r#"[{"Number":"abcd efgh","Misc":"çççççç"}]"#, false, &options).unwrap();
        assert_eq!(records[0].values[1], Value::Text("abcd".into()));
        assert_eq!(records[0].values[4], Value::Text("ççççç".into()));
        assert_eq!(warnings.iter().filter(|w| w.kind == WarningKind::TextTruncated).count(), 2);
    }

    #[test]
    fn max_records_is_clamped_to_grammar_bound() {
        let options = Options { max_records: 5000, ..Options::default() };
        let rows = vec![r#"{"Total":1}"#; 2500].join(",");
        let (records, warnings) = validate(&format!("[{rows}]"), false, &options).unwrap();
        assert_eq!(records.len(), MAX_REPETITION);
        assert_eq!(warnings.last().unwrap().kind, WarningKind::TooManyRecords);
    }

    #[test]
    fn numbers_beyond_the_grammar_are_rejected() {
        let text = r#"[{"Total":1e300,"Number":123456789012345678901234,"Misc":12345678901234567890},
                      {"Total":12345678901234567890,"Misc":1.5E+3,"Number":-0.10},
                      {"Total":99999999999999.99,"Misc":0.1234567},
                      {"Total":9999999999999.99,"Misc":-12.50}]"#;
        let (records, warnings) = validate(text, false, &Options::default()).unwrap();
        assert_eq!(
            records[0].values,
            [
                Value::Null,
                Value::Text("123456789012345678901234".into()),
                Value::Null,
                Value::Null,
                Value::Text("12345678901234567890".into())
            ]
        );
        assert_eq!(records[1].values[2], Value::Null);
        assert_eq!(records[1].values[4], Value::Text("1.5E+3".into()));
        assert_eq!(records[1].values[1], Value::Text("-0.10".into()));
        assert_eq!(records[2].values[2], Value::Null);
        assert_eq!(records[2].values[4], Value::Text("0.1234567".into()));
        assert_eq!(records[3].values[2], Value::Number(9_999_999_999_999.99));
        assert_eq!(canonical(&records[3].values[2]), "9999999999999.99");
        assert_eq!(records[3].values[4], Value::Number(-12.5));
        let invalid: Vec<(Option<usize>, Option<usize>)> = warnings
            .iter()
            .filter(|w| w.kind == WarningKind::InvalidValue)
            .map(|w| (w.record, w.field))
            .collect();
        assert_eq!(invalid, [(Some(0), Some(2)), (Some(1), Some(2)), (Some(2), Some(2))]);
        assert!(
            warnings[0].message.contains("“1e300”, which is outside the supported number format")
        );
    }

    #[test]
    fn exact_keys_beat_loose_matches_and_first_wins() {
        let (records, warnings) = validate(
            r#"[{"net":999,"Total":100,"total":5,"Number":"A","Number":"B"}]"#,
            false,
            &Options::default(),
        )
        .unwrap();
        assert_eq!(records[0].values[2], Value::Number(100.0));
        assert_eq!(records[0].values[1], Value::Text("A".into()));
        let messages: Vec<&str> = warnings.iter().map(|w| w.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Row 1, “Number”: the model returned 2 values for this column; the first one under the exact column name was used.",
                "Row 1, “Total”: the model returned 2 values for this column; the first one under the exact column name was used.",
            ]
        );
        let (records, _) =
            validate(r#"[{"total":5,"Total":100}]"#, false, &Options::default()).unwrap();
        assert_eq!(
            records[0].values[2],
            Value::Number(100.0),
            "exact key wins even when it comes last"
        );
        let (records, warnings) =
            validate(r#"[{"TOTAL":5,"total ":7}]"#, false, &Options::default()).unwrap();
        assert_eq!(records[0].values[2], Value::Number(5.0));
        assert!(warnings[0].message.contains("the first was used"));
    }

    #[test]
    fn rows_are_capped() {
        let options = Options { max_records: 2, ..Options::default() };
        let (records, warnings) =
            validate(r#"[{"Total":1},{"Total":2},{},{"Total":3},"junk"]"#, false, &options)
                .unwrap();
        assert_eq!(records.len(), 2);
        let kinds: Vec<WarningKind> = warnings.iter().map(|w| w.kind).collect();
        assert_eq!(
            kinds,
            [
                WarningKind::EmptyRecordDropped,
                WarningKind::EmptyRecordDropped,
                WarningKind::TooManyRecords
            ]
        );
    }

    #[test]
    fn placeholders() {
        for p in ["null", "N/A", "n.a.", "-", "—", "  ", "Unknown", "nicht angegeben", "Yok"] {
            assert_eq!(clean_text(p), None, "{p}");
        }
        for t in ["0", "NA-1", "Nil Corp", "-5"] {
            assert!(clean_text(t).is_some(), "{t}");
        }
        assert_eq!(clean_text("a\u{0}b\r\n c\u{200b}d").as_deref(), Some("a b c d"));
    }
}
