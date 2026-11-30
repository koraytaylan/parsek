//! Cross-field consistency checks.
//!
//! The grounding check cannot catch a value that is printed in the document
//! but belongs to another field — a line amount taken for the net amount,
//! say. Related fields can catch it: on every invoice net + tax = total,
//! quantity × unit price = line amount, and the due date does not precede
//! the issue date. A currency column must hold an ISO 4217 code (the
//! prompt asks for one; `TL` or `€` in it is reported as an invalid value).
//! Fields are related through their recognised
//! [`Concept`]; the checks run only when every value involved is present.
//!
//! A tax rate outside 0–50 % is reported as implausible (typically an
//! amount written into the rate column), and a tax amount of 0 with an
//! empty rate is reported so the user can enter the printed 0 % rate.
//!
//! Amounts are compared with a tolerance of five minor units (0.05) or
//! 0.01 % of the larger amount, whichever is greater, which absorbs
//! per-line tax rounding without hiding a swapped field.

use crate::Record;
use crate::concept::{Concept, concept};
use crate::currency::{is_iso_code, iso_code, unambiguous_code};
use crate::error::{Warning, WarningKind};
use crate::output::Validator;
use crate::schema::{Granularity, Schema};
use crate::text::words;
use crate::value::{Kind, Value, canonical};

/// Highest tax rate (in percent) that is plausible; the highest standard
/// VAT rates are around 27 %.
const MAX_PLAUSIBLE_TAX_RATE: f64 = 50.0;

/// Absolute tolerance for amount comparisons.
const ABSOLUTE_TOLERANCE: f64 = 0.05;
/// Relative tolerance for amount comparisons.
const RELATIVE_TOLERANCE: f64 = 1e-4;

/// Replaces, in columns recognised as a currency, a marker that denotes
/// exactly one currency (`TL`, `€`, `zł`, …) by its ISO 4217 code: the
/// conversion the prompt asks for, done deterministically when a model
/// copied the marker instead.
pub(crate) fn normalise_currencies(records: &mut [Record], schema: &Schema) {
    let fields: Vec<usize> = schema
        .fields
        .iter()
        .enumerate()
        .filter(|(_, f)| f.kind == Kind::Text && concept(&f.name) == Some(Concept::Currency))
        .map(|(i, _)| i)
        .collect();
    for record in records {
        for &field in &fields {
            if let Some(Value::Text(text)) = record.values.get_mut(field)
                && let Some(code) = unambiguous_code(text)
            {
                code.clone_into(text);
            }
        }
    }
}

/// Phrases (folded words) that label the amount due.
const DUE_LABELS: &[&str] = &[
    "amount due",
    "total due",
    "balance due",
    "amount payable",
    "due",
    "payable",
    "rechnungsbetrag",
    "zahlbetrag",
    "zahlbar",
    "montant du",
    "net a payer",
    "total a pagar",
    "importe a pagar",
    "totale da pagare",
    "te betalen",
    "valor a pagar",
    "genel toplam",
    "odenecek",
    "grand total",
];
/// Phrases that label a total, used when no amount-due label carries a currency.
const TOTAL_LABELS: &[&str] = &[
    "total",
    "gesamtbetrag",
    "gesamt",
    "summe",
    "brutto",
    "montant total",
    "importe total",
    "totale",
    "totaal",
    "valor total",
    "toplam",
];

/// The currency the document states its amount due in, when that can be
/// read deterministically: the last line labelled as the amount due (else
/// the last line labelled as a total) that carries exactly one currency —
/// an upper-case ISO 4217 code or a marker that denotes a single currency
/// (`€`, `£`, `TL`, …). `None` when no such line exists or it is ambiguous.
pub(crate) fn due_currency(pages: &[String]) -> Option<&'static str> {
    let mut due = None;
    let mut total = None;
    for line in pages.iter().flat_map(|page| page.lines()) {
        let folded = words(line);
        let labelled = |labels: &[&str]| {
            labels.iter().any(|label| {
                let parts: Vec<&str> = label.split(' ').collect();
                folded.windows(parts.len()).any(|w| w.iter().zip(&parts).all(|(a, b)| a == b))
            })
        };
        let (is_due, is_total) = (labelled(DUE_LABELS), labelled(TOTAL_LABELS));
        if !is_due && !is_total {
            continue;
        }
        let mut codes: Vec<&'static str> = Vec::new();
        let mut note = |code: &'static str| {
            if !codes.contains(&code) {
                codes.push(code);
            }
        };
        for token in line.split(|c: char| {
            c.is_whitespace() || c.is_ascii_digit() || matches!(c, '.' | ',' | ':' | '(' | ')')
        }) {
            if token.len() == 3 && token.bytes().all(|b| b.is_ascii_uppercase()) {
                if let Some(code) = iso_code(token) {
                    note(code);
                }
            } else if let Some(code) = unambiguous_code(token) {
                note(code);
            } else {
                for c in token.chars() {
                    if let Some(code) = unambiguous_code(c.encode_utf8(&mut [0; 4])) {
                        note(code);
                    }
                }
            }
        }
        if let [code] = codes.as_slice() {
            if is_due {
                due = Some(*code);
            } else {
                total = Some(*code);
            }
        }
    }
    due.or(total)
}

/// A problem with a currency code: not ISO 4217, or not the currency the
/// amount due is printed in.
fn currency_issue(code: &str, due_currency: Option<&str>) -> Option<(WarningKind, String)> {
    if !(code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) && is_iso_code(code)) {
        return Some((
            WarningKind::InvalidValue,
            format!("“{code}” is not an ISO 4217 currency code; please check it."),
        ));
    }
    let due = due_currency.filter(|due| *due != code)?;
    Some((
        WarningKind::Inconsistent,
        format!(
            "the amount due is printed in {due}, but this column says {code}; amounts and \
             currency should refer to the amount due."
        ),
    ))
}

/// A problem with the tax rate of `record`: implausible (outside 0–50 %), or
/// empty while the tax amount (`tax`, column `tax_key`) is 0.
fn rate_issue(
    record: &Record,
    rate_field: usize,
    tax: Option<f64>,
    tax_key: &str,
) -> Option<(WarningKind, String)> {
    match record.values.get(rate_field) {
        Some(Value::Number(r)) if !(0.0..=MAX_PLAUSIBLE_TAX_RATE).contains(r) => Some((
            WarningKind::ImplausibleValue,
            format!(
                "a tax rate of {} % is unlikely (an amount in the rate column?); please check it.",
                canonical(&Value::Number(*r))
            ),
        )),
        Some(Value::Null) if tax.is_some_and(|t| t.abs() < f64::EPSILON) => Some((
            WarningKind::Inconsistent,
            format!(
                "{tax_key} is 0 but the rate is empty; if the document prints a 0 % rate, enter 0."
            ),
        )),
        _ => None,
    }
}

/// `true` when `a` and `b` are equal within the tolerance.
pub(crate) fn amounts_agree(a: f64, b: f64) -> bool {
    let tolerance = ABSOLUTE_TOLERANCE.max(RELATIVE_TOLERANCE * a.abs().max(b.abs()));
    (a - b).abs() <= tolerance
}

/// Warnings for records whose related values contradict each other. Each
/// warning is attached to the field that the others determine (total, line
/// amount, due date) and names all fields involved; a contradiction repeated
/// on several line-item rows is reported once.
pub(crate) fn check(
    records: &[Record],
    schema: &Schema,
    granularity: Granularity,
    validator: &Validator<'_>,
    due_currency: Option<&str>,
) -> Vec<Warning> {
    let find = |wanted: Concept| {
        schema
            .fields
            .iter()
            .position(|f| f.kind == wanted.kind() && concept(&f.name) == Some(wanted))
    };
    let (net, tax, total) =
        (find(Concept::NetAmount), find(Concept::TaxAmount), find(Concept::TotalAmount));
    let (quantity, price, line) =
        (find(Concept::Quantity), find(Concept::UnitPrice), find(Concept::LineAmount));
    let (date, due) = (find(Concept::DocumentDate), find(Concept::DueDate));
    let currency = find(Concept::Currency);
    let rate = find(Concept::TaxRate);
    let key = |field: usize| validator.keys.get(field).map_or("", String::as_str);
    let number =
        |record: &Record, field: Option<usize>| match field.and_then(|f| record.values.get(f)) {
            Some(Value::Number(n)) => Some(*n),
            _ => None,
        };

    let mut warnings = Vec::new();
    let mut reported: Vec<(usize, String)> = Vec::new();
    let mut report = |warnings: &mut Vec<Warning>,
                      record: usize,
                      field: usize,
                      kind: WarningKind,
                      message: String| {
        if granularity == Granularity::PerLineItem && reported.contains(&(field, message.clone())) {
            return;
        }
        reported.push((field, message.clone()));
        warnings.push(Warning {
            kind,
            record: Some(record),
            field: Some(field),
            message: validator.located(record, field, &message),
        });
    };
    for (index, record) in records.iter().enumerate() {
        if let Some(currency_field) = currency
            && let Some(Value::Text(code)) = record.values.get(currency_field)
            && let Some((kind, message)) = currency_issue(code, due_currency)
        {
            report(&mut warnings, index, currency_field, kind, message);
        }
        if let Some(rate_field) = rate
            && let Some((kind, message)) =
                rate_issue(record, rate_field, number(record, tax), key(tax.unwrap_or_default()))
        {
            report(&mut warnings, index, rate_field, kind, message);
        }
        if let (Some(n), Some(t), Some(g), Some(total_field)) =
            (number(record, net), number(record, tax), number(record, total), total)
            && !amounts_agree(n + t, g)
        {
            let message = format!(
                "{} {} + {} {} does not equal {} {}; please check these amounts.",
                key(net.unwrap_or_default()),
                canonical(&Value::Number(n)),
                key(tax.unwrap_or_default()),
                canonical(&Value::Number(t)),
                key(total_field),
                canonical(&Value::Number(g)),
            );
            report(&mut warnings, index, total_field, WarningKind::Inconsistent, message);
        }
        if granularity == Granularity::PerLineItem
            && let (Some(q), Some(p), Some(a), Some(line_field)) =
                (number(record, quantity), number(record, price), number(record, line), line)
            && !amounts_agree(q * p, a)
        {
            let message = format!(
                "{} {} × {} {} does not equal {} {}; please check these amounts.",
                key(quantity.unwrap_or_default()),
                canonical(&Value::Number(q)),
                key(price.unwrap_or_default()),
                canonical(&Value::Number(p)),
                key(line_field),
                canonical(&Value::Number(a)),
            );
            report(&mut warnings, index, line_field, WarningKind::Inconsistent, message);
        }
        if let (Some(date_field), Some(due_field)) = (date, due)
            && let (Some(Value::Date(issued)), Some(Value::Date(payable))) =
                (record.values.get(date_field), record.values.get(due_field))
            && payable < issued
        {
            let message = format!(
                "{payable} is before the {} {issued}; please check the dates.",
                key(date_field)
            );
            report(&mut warnings, index, due_field, WarningKind::Inconsistent, message);
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::Options;
    use crate::schema::{Field, column_keys};
    use crate::value::Date;

    fn schema(granularity: Granularity) -> Schema {
        Schema {
            fields: vec![
                Field::new("Date", Kind::Date),
                Field::new("Due Date", Kind::Date),
                Field::new("Qty", Kind::Number),
                Field::new("Unit price", Kind::Number),
                Field::new("Line total", Kind::Number),
                Field::new("Net", Kind::Number),
                Field::new("VAT", Kind::Number),
                Field::new("Total", Kind::Number),
                Field::new("Currency", Kind::Text),
            ],
            granularity,
        }
    }

    fn num(n: f64) -> Value {
        Value::Number(n)
    }

    fn date(y: u16, m: u8, d: u8) -> Value {
        Value::Date(Date::new(y, m, d).unwrap())
    }

    fn run(rows: Vec<Vec<Value>>, granularity: Granularity) -> Vec<Warning> {
        let schema = schema(granularity);
        let keys = column_keys(&schema);
        let options = Options::default();
        let validator = Validator::new(&schema, &keys, granularity, &options, None);
        let records: Vec<Record> = rows.into_iter().map(|values| Record { values }).collect();
        check(&records, &schema, granularity, &validator, None)
    }

    #[test]
    fn tolerance() {
        let cases: &[(f64, f64, bool)] = &[
            (423.0, 423.0, true),
            (352.5 + 70.5, 423.0, true),
            (100.0, 100.05, true),
            (100.0, 100.06, false),
            (1_000_000.0, 1_000_090.0, true),
            (1_000_000.0, 1_000_200.0, false),
            (-119.0, -119.01, true),
            (20.0, 423.0, false),
            (0.0, 0.0, true),
        ];
        for &(a, b, expected) in cases {
            assert_eq!(amounts_agree(a, b), expected, "{a} vs {b}");
        }
    }

    #[test]
    fn consistent_rows_give_no_warnings() {
        let rows = vec![
            vec![
                date(2026, 11, 30),
                date(2026, 12, 15),
                num(2.0),
                num(10.0),
                num(20.0),
                num(352.5),
                num(70.5),
                num(423.0),
                Value::Text("EUR".into()),
            ],
            vec![
                date(2026, 11, 30),
                date(2026, 11, 30),
                num(3.0),
                num(0.333),
                num(1.0),
                num(1290.0),
                num(245.1),
                num(1535.1),
                Value::Text("TRY".into()),
            ],
            vec![
                date(2026, 1, 1),
                Value::Null,
                num(12.0),
                num(7.25),
                num(87.0),
                num(-100.0),
                num(-19.0),
                num(-119.0),
                Value::Null,
            ],
            vec![
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                num(20.0),
                Value::Null,
                num(423.0),
                Value::Text("CHF".into()),
            ],
        ];
        assert!(run(rows.clone(), Granularity::PerLineItem).is_empty());
        assert!(run(rows, Granularity::PerDocument).is_empty());
    }

    #[test]
    fn contradictions_are_reported_on_the_determined_field() {
        let wrong = vec![
            date(2026, 11, 30),
            date(2026, 11, 15),
            num(2.0),
            num(10.0),
            num(25.0),
            num(20.0),
            num(0.0),
            num(423.0),
            Value::Text("TL".into()),
        ];
        let warnings = run(vec![wrong.clone()], Granularity::PerDocument);
        let summary: Vec<(WarningKind, Option<usize>)> =
            warnings.iter().map(|w| (w.kind, w.field)).collect();
        assert_eq!(
            summary,
            [
                (WarningKind::InvalidValue, Some(8)),
                (WarningKind::Inconsistent, Some(7)),
                (WarningKind::Inconsistent, Some(1))
            ]
        );
        assert_eq!(
            warnings[0].message,
            "“Currency”: “TL” is not an ISO 4217 currency code; please check it."
        );
        assert_eq!(
            warnings[1].message,
            "“Total”: Net 20 + VAT 0 does not equal Total 423; please check these amounts."
        );
        assert_eq!(
            warnings[2].message,
            "“Due Date”: 2026-11-15 is before the Date 2026-11-30; please check the dates."
        );

        let warnings = run(vec![wrong.clone(), wrong], Granularity::PerLineItem);
        let summary: Vec<(Option<usize>, Option<usize>)> =
            warnings.iter().map(|w| (w.record, w.field)).collect();
        assert_eq!(
            summary,
            [(Some(0), Some(8)), (Some(0), Some(7)), (Some(0), Some(4)), (Some(0), Some(1))],
            "repeats are reported once"
        );
        assert_eq!(
            warnings[2].message,
            "Row 1, “Line total”: Qty 2 × Unit price 10 does not equal Line total 25; please check these amounts."
        );
    }

    #[test]
    fn reads_the_currency_of_the_amount_due() {
        let page = |text: &str| vec![text.to_owned()];
        let cases: &[(&str, Option<&str>)] = &[
            ("Subtotal 352.50\nTotal EUR €423.00", Some("EUR")),
            ("Rechnungsbetrag 1.535,10 €", Some("EUR")),
            ("Genel Toplam 8.100,60 TL", Some("TRY")),
            ("Total due (GBP) £2,208.00", Some("GBP")),
            (
                "Ocean Freight USD 2,450.00 0.9215 2,257.68\nSub-Total EUR 2,862.85\n\
                 Total USD 2,830.00\nAMOUNT DUE EUR 2,862.85\nUSD account: IBAN NL12",
                Some("EUR"),
            ),
            ("Total 423.00", None),
            ("Total $423.00", None),
            ("Total USD 5 / EUR 4.6", None),
            ("Payment due: 4 November 2026", None),
            ("Amount due EUR 10\nGrand total USD 11", Some("USD")),
        ];
        for (text, expected) in cases {
            assert_eq!(due_currency(&page(text)), *expected, "{text:?}");
        }
    }

    #[test]
    fn currency_contradicting_the_amount_due_is_reported() {
        let schema = schema(Granularity::PerDocument);
        let keys = column_keys(&schema);
        let options = Options::default();
        let validator = Validator::new(&schema, &keys, Granularity::PerDocument, &options, None);
        let mut values = vec![Value::Null; 8];
        values.push(Value::Text("USD".into()));
        let records = [Record { values }];
        let warnings = check(&records, &schema, Granularity::PerDocument, &validator, Some("EUR"));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, WarningKind::Inconsistent);
        assert_eq!(warnings[0].field, Some(8));
        assert!(warnings[0].message.contains("printed in EUR, but this column says USD"));
        assert!(
            check(&records, &schema, Granularity::PerDocument, &validator, Some("USD")).is_empty()
        );
        assert!(check(&records, &schema, Granularity::PerDocument, &validator, None).is_empty());
    }

    #[test]
    fn tax_rate_plausibility_and_zero_tax() {
        let schema = Schema {
            fields: vec![Field::new("VAT %", Kind::Number), Field::new("VAT", Kind::Number)],
            granularity: Granularity::PerDocument,
        };
        let keys = column_keys(&schema);
        let options = Options::default();
        let validator = Validator::new(&schema, &keys, Granularity::PerDocument, &options, None);
        let run = |rate: Value, tax: Value| {
            let records = [Record { values: vec![rate, tax] }];
            check(&records, &schema, Granularity::PerDocument, &validator, None)
                .into_iter()
                .map(|w| (w.kind, w.field, w.message))
                .collect::<Vec<_>>()
        };
        for (rate, tax) in [(0.0, 0.0), (20.0, 70.5), (7.7, 1.0), (50.0, 5.0)] {
            assert!(run(num(rate), num(tax)).is_empty(), "{rate} {tax}");
        }
        assert!(run(Value::Null, num(12.0)).is_empty());
        assert!(run(Value::Null, Value::Null).is_empty());
        let high = run(num(352.5), num(70.5));
        assert_eq!(high.len(), 1);
        assert_eq!((high[0].0, high[0].1), (WarningKind::ImplausibleValue, Some(0)));
        assert!(high[0].2.contains("a tax rate of 352.5 % is unlikely"));
        assert_eq!(run(num(-5.0), num(0.0)).len(), 1);
        let zero = run(Value::Null, num(0.0));
        assert_eq!(zero.len(), 1);
        assert_eq!((zero[0].0, zero[0].1), (WarningKind::Inconsistent, Some(0)));
        assert!(zero[0].2.contains("VAT is 0 but the rate is empty"));
    }

    #[test]
    fn currency_markers_become_codes() {
        let schema = schema(Granularity::PerDocument);
        let mut records = vec![Record {
            values: vec![Value::Null; 8].into_iter().chain([Value::Text("TL".into())]).collect(),
        }];
        normalise_currencies(&mut records, &schema);
        assert_eq!(records[0].values[8], Value::Text("TRY".into()));
        records[0].values[8] = Value::Text("kr".into());
        normalise_currencies(&mut records, &schema);
        assert_eq!(records[0].values[8], Value::Text("kr".into()), "ambiguous markers stay");
    }

    #[test]
    fn unrecognised_or_untyped_columns_are_not_checked() {
        let schema = Schema {
            fields: vec![
                Field::new("Net", Kind::Text),
                Field::new("VAT", Kind::Number),
                Field::new("Total", Kind::Number),
            ],
            granularity: Granularity::PerDocument,
        };
        let keys = column_keys(&schema);
        let options = Options::default();
        let validator = Validator::new(&schema, &keys, Granularity::PerDocument, &options, None);
        let records = [Record { values: vec![Value::Text("20".into()), num(0.0), num(423.0)] }];
        assert!(check(&records, &schema, Granularity::PerDocument, &validator, None).is_empty());
    }
}
