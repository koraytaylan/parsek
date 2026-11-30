//! GBNF grammar generation for llama.cpp.
//!
//! The grammar pins the output to `{"rows":[{…},…]}` where every row has
//! every column as a key, in schema order, and every value is constrained by
//! the column's kind. With it, a conforming generator cannot produce
//! malformed JSON, missing or extra keys, or a date that is not
//! `YYYY-MM-DD`; validation then only has to deal with semantics.
//!
//! The syntax is deliberately conservative: rule names are lowercase words
//! with dashes, literals use only the `\"`, `\\`, `\n`, `\r`, `\t` and `\xNN`
//! escapes, non-ASCII text is emitted as raw UTF-8 (llama.cpp decodes UTF-8
//! in literals), there is no recursion at all (so no left recursion), and
//! bounded repetition uses `x{m,n}`, which llama.cpp expands into a linear
//! chain of `n - m` small rules. llama.cpp refuses (or silently unbounds)
//! repetition counts above 2000, so both the text length bound and the row
//! bound are capped at [`MAX_REPETITION`].
//!
//! Whitespace is tightly bounded: at most one optional space after each `:`
//! and `,` inside a row, nothing anywhere else. Permissive JSON whitespace
//! rules are a known failure mode — a model can emit whitespace forever.

use std::fmt::Write as _;

use crate::Options;
use crate::json::quote;
use crate::layout::{ISSUER_KEY, MAX_PARTY_CHARS, RECIPIENT_KEY, layout};
use crate::schema::{Granularity, Schema, effective_schema, resolve_granularity};
use crate::value::{Kind, MAX_FRACTION_DIGITS, MAX_INTEGER_DIGITS, MAX_SIGNIFICANT_DIGITS};

/// Largest repetition count llama.cpp's grammar parser accepts.
pub(crate) const MAX_REPETITION: usize = 2000;

/// Returns the GBNF grammar (start rule `root`) for `schema` and
/// `granularity` (`Auto` is resolved with [`resolve_granularity`]). A
/// [`Kind::Any`] column whose header is recognised is constrained by its
/// inferred kind ([`infer_kind`](crate::infer_kind)).
///
/// The output is `{"rows":[` row (`,` row)* `]}` with exactly one row for
/// [`Granularity::PerDocument`] and `1..=max_records` rows for
/// [`Granularity::PerLineItem`]. Each row is a JSON object with every column
/// key in schema order (keys are the JSON-escaped headers, deduplicated as
/// `Name`, `Name (2)`, …). Values:
///
/// * date: `"YYYY-MM-DD"` (year 1000–2999, month 01–12, day 01–31) or `null`;
/// * number: optional `-`, up to 13 integer digits without leading zeros,
///   optional `.` and fraction digits — up to 6 after an integer part of at
///   most 9 digits, up to 2 after a longer one — and no exponent, so no
///   literal has more than 15 significant digits and every one is held
///   exactly by an `f64`; or `null`;
/// * boolean: `true`, `false` or `null`;
/// * text: a JSON string of at most `max_text_chars_per_value` characters
///   (capped at 2000) without control characters, backslashes or escapes
///   (so without `"` either: invoices hardly ever need them, and allowing
///   `\"` let small models "close" a string with an escaped quote and run
///   on into the next field); or `null`;
/// * any: a string, a number, `true`, `false` or `null`.
///
/// Description columns are limited to 120 characters and category, payment
/// status and payment method columns to 40 (or `max_text_chars_per_value`
/// if smaller). Counterparty and direction columns are not asked for: when
/// the schema has one, the row instead starts with the keys `_issuer` and
/// `_recipient` (company names, at most 120 characters), and the columns
/// are derived in code. `max_records` is clamped to `1..=2000`.
pub fn grammar(schema: &Schema, granularity: Granularity, options: &Options) -> String {
    let schema = &*effective_schema(schema);
    let granularity = match granularity {
        Granularity::Auto => resolve_granularity(schema),
        explicit => explicit,
    };
    let layout = layout(schema, options);
    let max_rows = options.max_records.clamp(1, MAX_REPETITION);
    let default_chars = options.max_text_chars_per_value.clamp(1, MAX_REPETITION);
    let text_rule = |cap: usize| {
        if cap == default_chars { "text".to_owned() } else { format!("text-{cap}") }
    };

    // (key, value rule) in output order: the party facts first, then every
    // column that is asked for.
    let mut entries: Vec<(&str, String)> = Vec::with_capacity(layout.columns.len() + 2);
    if layout.parties {
        let rule = text_rule(MAX_PARTY_CHARS.min(default_chars));
        entries.push((ISSUER_KEY, rule.clone()));
        entries.push((RECIPIENT_KEY, rule));
    }
    for column in layout.columns.iter().filter(|c| !c.derived) {
        let rule = match column.kind {
            Kind::Text => text_rule(column.max_chars),
            Kind::Number => "number".to_owned(),
            Kind::Date => "date".to_owned(),
            Kind::Boolean => "boolean".to_owned(),
            Kind::Any => "any".to_owned(),
        };
        entries.push((&column.key, rule));
    }

    let mut out = String::with_capacity(1024 + entries.len() * 48);
    out.push_str("root ::= \"{\\\"rows\\\":[\" row ");
    if granularity == Granularity::PerLineItem && max_rows > 1 {
        let _ = write!(out, "(\",\" ws row){{0,{}}} ", max_rows - 1);
    }
    out.push_str("\"]}\"\n");

    out.push_str("row ::= \"{\"");
    for (index, (key, rule)) in entries.iter().enumerate() {
        if index > 0 {
            out.push_str(" \",\" ws");
        }
        let _ = write!(out, " {} ws {rule}", gbnf_literal(&format!("{}:", quote(key))));
    }
    out.push_str(" \"}\"\n");
    out.push_str("ws ::= \" \"?\n");

    let used = |rule: &str| entries.iter().any(|(_, r)| r == rule);
    let any = used("any");
    if used("date") {
        out.push_str(
            "date ::= \"\\\"\" [12] [0-9] [0-9] [0-9] \"-\" (\"0\" [1-9] | \"1\" [0-2]) \"-\" \
             (\"0\" [1-9] | [12] [0-9] | \"3\" [01]) \"\\\"\" | \"null\"\n",
        );
    }
    if used("number") {
        out.push_str("number ::= num | \"null\"\n");
    }
    if used("boolean") {
        out.push_str("boolean ::= \"true\" | \"false\" | \"null\"\n");
    }
    // Text rules in a fixed order: the default first, then by length.
    let mut caps: Vec<usize> = entries
        .iter()
        .filter_map(|(_, rule)| match rule.as_str() {
            "text" => Some(default_chars),
            other => other.strip_prefix("text-").and_then(|n| n.parse().ok()),
        })
        .collect();
    if any {
        caps.push(default_chars);
    }
    caps.sort_unstable_by_key(|&cap| (cap != default_chars, cap));
    caps.dedup();
    for &cap in &caps {
        let suffix = if cap == default_chars { String::new() } else { format!("-{cap}") };
        if cap != default_chars || entries.iter().any(|(_, r)| r == "text") {
            let _ = writeln!(out, "text{suffix} ::= string{suffix} | \"null\"");
        }
    }
    if any {
        out.push_str("any ::= string | num | \"true\" | \"false\" | \"null\"\n");
    }
    if used("number") || any {
        // Integers of up to 9 digits take up to 6 decimals, longer ones (up to
        // 13 digits) up to 2, so no literal exceeds 15 significant digits.
        let short = MAX_SIGNIFICANT_DIGITS - MAX_FRACTION_DIGITS;
        let long_fraction = MAX_SIGNIFICANT_DIGITS - MAX_INTEGER_DIGITS;
        let _ = writeln!(
            out,
            "num ::= \"-\"? ((\"0\" | [1-9] [0-9]{{0,{}}}) (\".\" [0-9]{{1,{MAX_FRACTION_DIGITS}}})? \
             | [1-9] [0-9]{{{},{}}} (\".\" [0-9]{{1,{long_fraction}}})?)",
            short - 1,
            short,
            MAX_INTEGER_DIGITS - 1
        );
    }
    for &cap in &caps {
        let suffix = if cap == default_chars { String::new() } else { format!("-{cap}") };
        let _ = writeln!(out, "string{suffix} ::= \"\\\"\" char{{0,{cap}}} \"\\\"\"");
    }
    if !caps.is_empty() {
        out.push_str("char ::= [^\"\\\\\\x00-\\x1F\\x7F]\n");
    }
    out
}

/// `s` as a GBNF string literal: `"` and `\` escaped, line breaks and tabs
/// as `\n`/`\r`/`\t`, other control characters as `\xNN`, everything else
/// (including non-ASCII) as raw UTF-8.
fn gbnf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 || c == '\u{7f}' => {
                let _ = write!(out, "\\x{:02X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::gbnf::Grammar;
    use crate::schema::Field;

    fn schema(fields: &[(&str, Kind)], granularity: Granularity) -> Schema {
        Schema { fields: fields.iter().map(|(n, k)| Field::new(*n, *k)).collect(), granularity }
    }

    fn sample() -> Schema {
        schema(
            &[
                ("Date", Kind::Date),
                ("Invoice No", Kind::Text),
                ("Vendor", Kind::Text),
                ("Net", Kind::Number),
                ("VAT", Kind::Number),
                ("Total", Kind::Number),
                ("Currency", Kind::Text),
                ("Paid", Kind::Boolean),
            ],
            Granularity::PerDocument,
        )
    }

    fn compile(schema: &Schema, options: &Options) -> Grammar {
        let text = grammar(schema, schema.granularity, options);
        Grammar::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    }

    fn row(values: &[&str]) -> String {
        let keys = ["Date", "Invoice No", "Vendor", "Net", "VAT", "Total", "Currency", "Paid"];
        let pairs: Vec<String> =
            keys.iter().zip(values).map(|(k, v)| format!("\"{k}\":{v}")).collect();
        format!("{{{}}}", pairs.join(","))
    }

    const GOOD: [&str; 8] =
        ["\"2026-01-31\"", "\"RE-1\"", "\"Acme GmbH\"", "100", "19.5", "-119.5", "\"EUR\"", "true"];

    #[test]
    fn grammar_is_well_formed_and_deterministic() {
        let options = Options::default();
        let a = grammar(&sample(), Granularity::PerDocument, &options);
        assert_eq!(a, grammar(&sample(), Granularity::PerDocument, &options));
        let g = compile(&sample(), &options);
        assert!(!g.has_rule("any"), "unused rules are not emitted");
    }

    #[test]
    fn accepts_valid_output() {
        let g = compile(&sample(), &Options::default());
        let valid = format!("{{\"rows\":[{}]}}", row(&GOOD));
        assert!(g.matches(&valid), "{valid}");
        let nulls = format!("{{\"rows\":[{}]}}", row(&["null"; 8]));
        assert!(g.matches(&nulls));
        let spaced_row = row(&GOOD).replace("\":", "\": ").replace(",\"", ", \"");
        let spaced = format!("{{\"rows\":[{spaced_row}]}}");
        assert!(g.matches(&spaced), "{spaced}");
        let text = format!(
            "{{\"rows\":[{}]}}",
            row(&[
                "null",
                "\"a'b c/d (x) ÄÖÜ ₺ 漢\"",
                "\"\"",
                "0",
                "0.000001",
                "1234567890123.45",
                "null",
                "false"
            ])
        );
        assert!(g.matches(&text), "{text}");
    }

    #[test]
    fn rejects_invalid_forms_per_kind() {
        let g = compile(&sample(), &Options::default());
        let reject = |index: usize, value: &str| {
            let mut values = GOOD;
            values[index] = value;
            let out = format!("{{\"rows\":[{}]}}", row(&values));
            assert!(!g.matches(&out), "accepted {value} for column {index}: {out}");
        };
        for bad in [
            "\"2026-1-31\"",
            "\"31.01.2026\"",
            "\"2026-13-01\"",
            "\"2026-00-10\"",
            "\"2026-01-32\"",
            "2026",
            "\"\"",
            "\"0999-01-01\"",
        ] {
            reject(0, bad);
        }
        for bad in [
            "1e3",
            "01",
            "1.",
            ".5",
            "+1",
            "\"1\"",
            "1234567890123456",
            "12345678901234",
            "1234567890.123",
            "99999999999999.99",
            "1.1234567",
            "--1",
            "NaN",
            "true",
            "1,5",
        ] {
            reject(3, bad);
        }
        for bad in [
            "\"a\nb\"",
            "\"a\\nb\"",
            "\"a\\u0041\"",
            "\"tab\there\"",
            "5",
            "true",
            "'x'",
            "\"unterminated",
            "\"a\\\"b\"",
            "\"a\\\\b\"",
            "\"a\\/b\"",
            "\"Widget A\\\", \"",
        ] {
            reject(1, bad);
        }
        for bad in ["\"true\"", "1", "yes", "True"] {
            reject(7, bad);
        }
    }

    #[test]
    fn every_number_the_grammar_admits_is_exact() {
        let s = schema(&[("N", Kind::Number)], Granularity::PerDocument);
        let g = compile(&s, &Options::default());
        let doc = |n: &str| format!("{{\"rows\":[{{\"N\":{n}}}]}}");
        for literal in [
            "9999999999999.99",
            "-9999999999999.99",
            "1000000000000.01",
            "999999999.999999",
            "-0.000001",
            "123456789.123456",
            "1234567890123",
            "0",
        ] {
            assert!(g.matches(&doc(literal)), "{literal}");
            let value = crate::value::plain_decimal(literal).map(crate::Value::Number).unwrap();
            assert_eq!(crate::canonical(&value), literal);
        }
    }

    #[test]
    fn rejects_structural_deviations() {
        let g = compile(&sample(), &Options::default());
        let valid = format!("{{\"rows\":[{}]}}", row(&GOOD));
        let cases = [
            format!("{{\"rows\":[{}]}} ", row(&GOOD)),
            format!(" {{\"rows\":[{}]}}", row(&GOOD)),
            format!("{{\"rows\":[{},{}]}}", row(&GOOD), row(&GOOD)),
            "{\"rows\":[]}".to_owned(),
            valid.replace("\":", "\":  "),
            valid.replace("\":", "\":\n"),
            valid.replace("\"Vendor\"", "\"vendor\""),
            valid.replace("\"Paid\":true", "\"Paid\":true,\"Extra\":1"),
            valid.replace(",\"Paid\":true", ""),
            valid.replace("{\"rows\":[{", "{ \"rows\":[{"),
        ];
        for case in cases {
            assert!(!g.matches(&case), "{case}");
        }
    }

    #[test]
    fn line_items_bound_rows() {
        let s = schema(&[("Item", Kind::Text), ("Qty", Kind::Number)], Granularity::PerLineItem);
        let options = Options { max_records: 3, ..Options::default() };
        let g = compile(&s, &options);
        let r = "{\"Item\":\"A\",\"Qty\":1}";
        for n in 1..=3 {
            let rows = vec![r; n].join(", ");
            assert!(g.matches(&format!("{{\"rows\":[{rows}]}}")), "{n}");
        }
        assert!(!g.matches(&format!("{{\"rows\":[{}]}}", [r; 4].join(","))));
        assert!(!g.matches("{\"rows\":[]}"));

        let one = grammar(
            &s,
            Granularity::PerLineItem,
            &Options { max_records: 1, ..Options::default() },
        );
        assert!(!one.contains("ws row"), "a single row needs no repetition: {one}");
        let many = grammar(
            &s,
            Granularity::PerLineItem,
            &Options { max_records: 1_000_000, ..Options::default() },
        );
        assert!(many.contains("{0,1999}"));
        assert!(Grammar::parse(&many).is_ok());
    }

    #[test]
    fn text_length_is_bounded() {
        let s = schema(&[("Note", Kind::Text)], Granularity::PerDocument);
        let g = compile(&s, &Options { max_text_chars_per_value: 5, ..Options::default() });
        assert!(g.matches("{\"rows\":[{\"Note\":\"ab'de\"}]}"));
        assert!(!g.matches("{\"rows\":[{\"Note\":\"abcdef\"}]}"));
        let huge = grammar(
            &s,
            Granularity::PerDocument,
            &Options { max_text_chars_per_value: usize::MAX, ..Options::default() },
        );
        assert!(huge.contains("char{0,2000}"));
    }

    #[test]
    fn duplicate_and_non_ascii_headers() {
        let s = schema(
            &[
                ("Tutar", Kind::Number),
                ("Tutar", Kind::Number),
                ("Açıklama \"özel\"", Kind::Text),
                ("Größe\\", Kind::Any),
            ],
            Granularity::PerDocument,
        );
        let text = grammar(&s, s.granularity, &Options::default());
        assert!(text.contains("\"\\\"Açıklama \\\\\\\"özel\\\\\\\"\\\":\""), "{text}");
        let g = Grammar::parse(&text).unwrap();
        let out = "{\"rows\":[{\"Tutar\":1,\"Tutar (2)\":2,\"Açıklama \\\"özel\\\"\":\"x\",\"Größe\\\\\":\"y\"}]}";
        assert!(g.matches(out), "{text}");
        for any in ["1.5", "true", "false", "null", "\"s\""] {
            let out = format!(
                "{{\"rows\":[{{\"Tutar\":1,\"Tutar (2)\":2,\"Açıklama \\\"özel\\\"\":null,\"Größe\\\\\":{any}}}]}}"
            );
            assert!(g.matches(&out), "{out}");
        }
        assert!(!g.matches("{\"rows\":[{\"Tutar\":1,\"Tutar\":2,\"Açıklama \\\"özel\\\"\":null,\"Größe\\\\\":null}]}"));
        let crate::json::Json::Object(root) = crate::json::parse(out).unwrap() else { panic!() };
        let crate::json::Json::Array(rows) = &root[0].1 else { panic!() };
        let crate::json::Json::Object(row) = &rows[0] else { panic!() };
        assert_eq!(row[2].0, "Açıklama \"özel\"");
    }

    #[test]
    fn literal_escaping() {
        assert_eq!(gbnf_literal("a\"b\\c\nd\u{1}é"), "\"a\\\"b\\\\c\\nd\\x01é\"");
    }
}
