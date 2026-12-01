//! The stepwise answer: the code writes the answer's JSON, every fixed part
//! and every value the document states, and the model is asked only where it
//! has a real choice: which of the values the document offers is meant, or
//! whether it wants a value the document does not offer.
//!
//! The text has the shape [`crate::grammar`] describes, in either of the two
//! layouts models write: compact, or with a space after `:` and `,`.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use crate::Options;
use crate::candidates::Candidates;
use crate::concept::Concept;
use crate::generator::{Free, GeneratorError, Picked, Stepper};
use crate::grammar::MAX_REPETITION;
use crate::json::quote;
use crate::layout::{ISSUER_KEY, Layout, MAX_PARTY_CHARS, RECIPIENT_KEY, layout};
use crate::schema::{Granularity, Schema};
use crate::solver::{ItemRow, Solved};
use crate::value::{Date, Kind, plain_decimal};

/// A value whose listed options get less than this share of the model's
/// probability is taken as something the model wants to write itself.
const MIN_LISTED: f32 = 0.05;
/// Totals and item lines that a rule found are not left: the rule only
/// applies when the printed amounts add up, and where the model was allowed
/// to turn away from such a set, small models wrote worse amounts instead.
const RULED: f32 = 0.0;
/// Longest date the model writes itself, in characters.
const DATE_CHARS: usize = 64;
/// Longest number the model writes itself, in characters.
const NUMBER_CHARS: usize = 24;

/// The opening of the answer, up to the first key.
const OPEN: &str = "{\"rows\":[{";

/// The closing of the answer.
const CLOSE: &str = "}]}";

/// The punctuation of one layout of the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Style {
    /// What follows a key.
    colon: &'static str,
    /// What separates two entries of a row.
    comma: &'static str,
    /// What separates two rows, up to the first key of the next row.
    row_gap: &'static str,
}

/// The layouts models write: with or without a space after `:`, and
/// independently with or without one after `,`.
const STYLES: [Style; 4] = [
    Style { colon: ":", comma: ",", row_gap: "},{" },
    Style { colon: ":", comma: ", ", row_gap: "}, {" },
    Style { colon: ": ", comma: ",", row_gap: "},{" },
    Style { colon: ": ", comma: ", ", row_gap: "}, {" },
];

/// One way to write a value: what stands between its key and the value,
/// and what follows the value.
struct Around {
    lead: &'static str,
    after: String,
}

/// One entry of a row: a key and the kind of value it takes.
struct Entry {
    /// The JSON key, already quoted.
    key: String,
    /// The schema field index; `None` for the two party entries.
    field: Option<usize>,
    kind: Kind,
    concept: Option<Concept>,
    /// Longest text in characters.
    limit: usize,
}

/// How the value of an entry is asked for.
enum Cell {
    /// The model picks one of these literals; `null` is always the last one.
    Literals { literals: Vec<String>, min_listed: f32 },
    /// Text or `null`.
    Free,
    /// Text, a number, `true`, `false` or `null`.
    Any,
}

/// The form of value the model writes itself when none of the options fits.
#[derive(Clone, Copy)]
enum Form {
    /// A bare number.
    Number,
    /// A JSON string of at most this many characters.
    Quoted(usize),
}

/// Entries whose values are decided together. Each combination gives one
/// literal per entry, in the order of `entries`; the alive combinations are
/// the ones that agree with every pick so far.
struct Group {
    entries: Vec<usize>,
    combos: Vec<Vec<String>>,
    /// Below which share of its literals the model may write its own value.
    min_listed: f32,
}

/// A stepwise answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    /// The answer in the form the grammar of [`crate::grammar`] produces.
    pub(crate) text: String,
    /// `(row, schema field index)` of every value the model wrote itself
    /// instead of picking a listed one.
    pub(crate) unlisted: Vec<(usize, usize)>,
}

/// Whether a document with these findings is answered stepwise for
/// `schema` (the effective schema). One row per document always is. One row
/// per line item only is when the item lines were found and it is clear
/// which column takes a line's amount; a sheet where that could also be the
/// document total is left to the model.
pub(crate) fn applies(
    schema: &Schema,
    granularity: Granularity,
    options: &Options,
    solved: &Solved,
) -> bool {
    match granularity {
        Granularity::PerDocument => true,
        Granularity::PerLineItem => {
            let default_chars = options.max_text_chars_per_value.clamp(1, MAX_REPETITION);
            solved.items.is_some()
                && line_amount(&entries(&layout(schema, options), default_chars))
                    != LineAmount::Unclear
        }
        Granularity::Auto => false,
    }
}

/// Which entry takes an item line's amount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineAmount {
    /// This one.
    Entry(usize),
    /// The sheet has no such column.
    Absent,
    /// It cannot be told: several candidates, or a total column that might
    /// be meant per line.
    Unclear,
}

/// The entry that takes an item line's amount: the line-amount column, or
/// else the only number column without a known meaning next to a quantity
/// and a unit price.
fn line_amount(entries: &[Entry]) -> LineAmount {
    let has = |concept| entries.iter().any(|e| e.concept == Some(concept));
    if let Some(line) = entries.iter().position(|e| e.concept == Some(Concept::LineAmount)) {
        return LineAmount::Entry(line);
    }
    let plain: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == Kind::Number && e.concept.is_none())
        .map(|(index, _)| index)
        .collect();
    match plain.as_slice() {
        [only] if has(Concept::Quantity) && has(Concept::UnitPrice) => LineAmount::Entry(*only),
        [] if !has(Concept::TotalAmount) => LineAmount::Absent,
        _ => LineAmount::Unclear,
    }
}

/// Answers stepwise. `schema` is the effective schema, `granularity` is
/// resolved (never `Auto`), `file_name` is the sanitised document name, and
/// `on_text` receives the answer piece by piece as it grows.
///
/// # Errors
///
/// Whatever the stepper reports.
#[allow(clippy::too_many_arguments, reason = "one call site; a struct would only rename them")]
pub(crate) fn answer(
    stepper: &mut dyn Stepper,
    schema: &Schema,
    granularity: Granularity,
    options: &Options,
    file_name: &str,
    candidates: &Candidates,
    solved: &Solved,
    cancel: &AtomicBool,
    on_text: &mut dyn FnMut(&str),
) -> Result<Answer, GeneratorError> {
    let layout = layout(schema, options);
    let default_chars = options.max_text_chars_per_value.clamp(1, MAX_REPETITION);
    let entries = entries(&layout, default_chars);
    let mut text = String::new();
    let Some(first) = entries.first() else {
        // No column at all: nothing to ask, the grammar has one empty row.
        let empty = "{\"rows\":[{}]}".to_owned();
        emit(&mut text, on_text, &empty);
        return Ok(Answer { text, unlisted: Vec::new() });
    };

    let first_key = first.key.clone();
    let start = format!("{OPEN}{first_key}");
    stepper.fixed(&start);
    emit(&mut text, on_text, &start);

    let items = match granularity {
        Granularity::PerLineItem => solved.items.as_deref(),
        _ => None,
    };
    let max_rows = options.max_records.clamp(1, MAX_REPETITION);
    let rows = items.map_or(1, |items| items.len().clamp(1, max_rows));
    let mut unlisted = Vec::new();
    // Models write JSON with or without a space after `:` and after `,`, and
    // a model asked in a layout that is not its own answers `null`. The
    // opening does not show the habit; the first value does, so it is offered
    // in every layout and settles the layout of the rest.
    let mut style: Option<Style> = None;
    // The literals of the first row, which the later rows repeat.
    let mut first_row: Vec<String> = Vec::with_capacity(entries.len());
    for row in 0..rows {
        let item = items.and_then(|items| items.get(row));
        let mut groups = row_groups(&entries, solved, item);
        for (index, entry) in entries.iter().enumerate() {
            // Layouts that write this value the same way (a row with one
            // entry has no `,`) are offered once.
            let styles: Vec<Style> = if let Some(style) = style {
                vec![style]
            } else {
                let mut different: Vec<Style> = Vec::with_capacity(STYLES.len());
                for candidate in STYLES {
                    let way = around(candidate, &entries, &first_key, index, row, rows);
                    let seen = different.iter().any(|&kept| {
                        let other = around(kept, &entries, &first_key, index, row, rows);
                        other.lead == way.lead && other.after == way.after
                    });
                    if !seen {
                        different.push(candidate);
                    }
                }
                different
            };
            let around: Vec<Around> = styles
                .iter()
                .map(|&style| around(style, &entries, &first_key, index, row, rows))
                .collect();
            if row > 0
                && repeated(entry)
                && let [only] = around.as_slice()
            {
                let piece = format!("{}{}{}", only.lead, first_row[index], only.after);
                stepper.fixed(&piece);
                emit(&mut text, on_text, &piece);
                continue;
            }
            let asked = if let Some((group, slot)) = group_slot(&groups, index) {
                let literals = distinct(
                    groups[group]
                        .combos
                        .iter()
                        .filter_map(|combo| combo.get(slot).cloned())
                        .collect(),
                );
                let min_listed = groups[group].min_listed;
                let asked = pick(stepper, &literals, min_listed, form(entry), &around, cancel)?;
                if asked.written {
                    // The model's own value fits no combination: the group
                    // is dropped and its other entries are asked as usual.
                    groups.retain(|g| !g.entries.contains(&index));
                } else {
                    groups[group].combos.retain(|combo| combo.get(slot) == Some(&asked.literal));
                }
                asked
            } else {
                ask_entry(stepper, entry, cell_of(entry, candidates, file_name), &around, cancel)?
            };
            if style.is_none() {
                let picked = styles.get(asked.way).copied().ok_or_else(bad_pick)?;
                log::debug!(
                    "stepwise answer with {:?} after a key and {:?} between entries",
                    picked.colon,
                    picked.comma
                );
                style = Some(picked);
            }
            let Some(way) = around.get(asked.way) else { return Err(bad_pick()) };
            if asked.written {
                log::debug!("row {row}: the model wrote {} itself: {}", entry.key, asked.literal);
                if let Some(field) = entry.field {
                    unlisted.push((row, field));
                }
            }
            emit(&mut text, on_text, &format!("{}{}{}", way.lead, asked.literal, way.after));
            if row == 0 {
                first_row.push(asked.literal);
            }
        }
    }
    Ok(Answer { text, unlisted })
}

/// Hands `piece` to the caller and appends it to the text.
fn emit(text: &mut String, on_text: &mut dyn FnMut(&str), piece: &str) {
    text.push_str(piece);
    on_text(piece);
}

/// The error for a pick the stepper cannot have made: an index that was not
/// offered, or `Unlisted` where the options must be listed.
fn bad_pick() -> GeneratorError {
    GeneratorError::failed("The model picked an option that was not offered.")
}

/// The entries of a row, in output order: the two party keys first, then
/// every column that is asked for.
fn entries(layout: &Layout, default_chars: usize) -> Vec<Entry> {
    let mut entries = Vec::with_capacity(layout.columns.len() + 2);
    if layout.parties {
        let limit = MAX_PARTY_CHARS.min(default_chars);
        for key in [ISSUER_KEY, RECIPIENT_KEY] {
            entries.push(Entry {
                key: quote(key),
                field: None,
                kind: Kind::Text,
                concept: None,
                limit,
            });
        }
    }
    for (index, column) in layout.columns.iter().enumerate() {
        if column.derived {
            continue;
        }
        entries.push(Entry {
            key: quote(&column.key),
            field: Some(index),
            kind: column.kind,
            concept: column.concept(),
            limit: column.max_chars,
        });
    }
    entries
}

/// Whether the entry has the same value in every row, so that the later
/// rows repeat the first row's literal instead of asking again.
fn repeated(entry: &Entry) -> bool {
    entry.field.is_none()
        || matches!(
            entry.concept,
            Some(
                Concept::DocumentDate
                    | Concept::DueDate
                    | Concept::DocumentNumber
                    | Concept::Vendor
                    | Concept::Customer
                    | Concept::NetAmount
                    | Concept::TaxAmount
                    | Concept::TotalAmount
                    | Concept::Currency
                    | Concept::Paid
                    | Concept::Identifier
                    | Concept::SourceFile
                    | Concept::PaymentStatus
                    | Concept::Reference
                    | Concept::PaymentMethod
            )
        )
}

/// What surrounds the value of an entry in `style`: before it what follows
/// a key, after it the separator and the next key, or the separator between
/// rows and the first key, or the closing.
fn around(
    style: Style,
    entries: &[Entry],
    first_key: &str,
    index: usize,
    row: usize,
    rows: usize,
) -> Around {
    let after = if let Some(next) = entries.get(index + 1) {
        format!("{}{}", style.comma, next.key)
    } else if row + 1 < rows {
        format!("{}{first_key}", style.row_gap)
    } else {
        CLOSE.to_owned()
    };
    Around { lead: style.colon, after }
}

/// The form the model writes an entry's value in when none of its options fits.
fn form(entry: &Entry) -> Form {
    match entry.kind {
        Kind::Text => Form::Quoted(entry.limit),
        Kind::Date => Form::Quoted(DATE_CHARS),
        Kind::Number | Kind::Boolean | Kind::Any => Form::Number,
    }
}

/// How the value of an entry is asked for, when no group decides it.
fn cell_of(entry: &Entry, candidates: &Candidates, file_name: &str) -> Cell {
    let listed = |literals: Vec<String>| Cell::Literals { literals, min_listed: MIN_LISTED };
    match entry.kind {
        Kind::Date => listed(with_null(date_options(candidates))),
        Kind::Number => listed(with_null(number_options(entry.concept, candidates))),
        Kind::Boolean => Cell::Literals {
            literals: vec!["true".to_owned(), "false".to_owned(), "null".to_owned()],
            min_listed: 0.0,
        },
        Kind::Any => Cell::Any,
        Kind::Text => match entry.concept {
            Some(Concept::DocumentNumber | Concept::Reference | Concept::Identifier)
                if !candidates.idents.is_empty() =>
            {
                let idents = candidates.idents.iter().map(|m| quote(&m.text)).collect();
                listed(with_null(distinct(idents)))
            }
            Some(Concept::Currency) if !candidates.currencies.is_empty() => {
                listed(with_null(candidates.currencies.iter().map(|c| quote(c)).collect()))
            }
            Some(Concept::SourceFile) => listed(vec![quote(file_name), "null".to_owned()]),
            _ => Cell::Free,
        },
    }
}

fn with_null(mut literals: Vec<String>) -> Vec<String> {
    literals.push("null".to_owned());
    literals
}

/// Every date the document prints, the day-first reading before the
/// month-first one, as JSON strings without `null`.
fn date_options(candidates: &Candidates) -> Vec<String> {
    let dates = candidates
        .dates
        .iter()
        .map(|m| m.date.to_string())
        .chain(candidates.dates.iter().filter_map(|m| m.swapped).map(|d| d.to_string()));
    distinct(dates.map(|d| quote(&d)).collect())
}

/// The numbers of the document: the percentages for a tax rate when there
/// are any, otherwise the plain numbers.
fn number_options(concept: Option<Concept>, candidates: &Candidates) -> Vec<String> {
    let rate = concept == Some(Concept::TaxRate) && candidates.numbers.iter().any(|m| m.percent);
    let literals = candidates
        .numbers
        .iter()
        .filter(|m| m.percent == rate)
        .map(|m| m.literal.clone())
        .collect();
    distinct(literals)
}

/// Keeps the first occurrence of each literal, in order.
fn distinct(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|item| seen.insert(item.clone())).collect()
}

/// The groups of a row: the allowed date pairs, the allowed totals, and the
/// item line's factors and amount.
fn row_groups(entries: &[Entry], solved: &Solved, item: Option<&ItemRow>) -> Vec<Group> {
    let mut groups: Vec<Group> = date_group(entries, solved).into_iter().collect();
    groups.extend(total_group(entries, solved));
    groups.extend(item.and_then(|item| item_group(entries, item)));
    groups
}

/// The issue and due date, decided together by the allowed pairs.
fn date_group(entries: &[Entry], solved: &Solved) -> Option<Group> {
    let issue = entries
        .iter()
        .position(|e| e.kind == Kind::Date && e.concept == Some(Concept::DocumentDate))?;
    let due =
        entries.iter().position(|e| e.kind == Kind::Date && e.concept == Some(Concept::DueDate))?;
    if solved.date_pairs.is_empty() {
        return None;
    }
    let combos =
        solved.date_pairs.iter().map(|&(a, b)| vec![date_literal(a), date_literal(b)]).collect();
    Some(Group { entries: vec![issue, due], combos, min_listed: MIN_LISTED })
}

fn date_literal(date: Option<Date>) -> String {
    date.map_or_else(|| "null".to_owned(), |d| quote(&d.to_string()))
}

/// Net, tax and total, decided together by the allowed triples.
fn total_group(entries: &[Entry], solved: &Solved) -> Option<Group> {
    if solved.triples.is_empty() {
        return None;
    }
    let net = entries
        .iter()
        .position(|e| e.kind == Kind::Number && e.concept == Some(Concept::NetAmount))?;
    let tax = entries
        .iter()
        .position(|e| e.kind == Kind::Number && e.concept == Some(Concept::TaxAmount))?;
    let total = entries
        .iter()
        .position(|e| e.kind == Kind::Number && e.concept == Some(Concept::TotalAmount))?;
    let combos = solved
        .triples
        .iter()
        .map(|t| vec![t.net.clone(), t.tax.clone(), t.total.clone()])
        .collect();
    Some(Group { entries: vec![net, tax, total], combos, min_listed: RULED })
}

/// The quantity, unit price and amount of an item line. The two factors may
/// be printed either way round; each order is one combination.
fn item_group(entries: &[Entry], item: &ItemRow) -> Option<Group> {
    let quantity = entries.iter().position(|e| e.concept == Some(Concept::Quantity));
    let price = entries.iter().position(|e| e.concept == Some(Concept::UnitPrice));
    let amount = match line_amount(entries) {
        LineAmount::Entry(index) => Some(index),
        LineAmount::Absent | LineAmount::Unclear => None,
    };
    let slots: Vec<usize> = [quantity, price, amount].into_iter().flatten().collect();
    if slots.is_empty() {
        return None;
    }
    let mut orders = vec![(item.first.as_str(), item.second.as_str())];
    if item.first != item.second {
        orders.push((item.second.as_str(), item.first.as_str()));
    }
    let combos = orders
        .into_iter()
        .map(|(factor_a, factor_b)| {
            [
                quantity.map(|_| factor_a),
                price.map(|_| factor_b),
                amount.map(|_| item.amount.as_str()),
            ]
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect()
        })
        .collect();
    Some(Group { entries: slots, combos, min_listed: RULED })
}

/// The position of entry `index` in a group: the group's number and the
/// entry's slot in that group's combinations.
fn group_slot(groups: &[Group], index: usize) -> Option<(usize, usize)> {
    groups.iter().enumerate().find_map(|(group, g)| {
        g.entries.iter().position(|&entry| entry == index).map(|slot| (group, slot))
    })
}

/// The value of an entry as it was asked for.
struct Asked {
    literal: String,
    /// Whether the model wrote it itself instead of picking a listed one.
    written: bool,
    /// Which of the offered ways to write it was taken.
    way: usize,
}

/// Asks for the value of an entry that no group decides.
fn ask_entry(
    stepper: &mut dyn Stepper,
    entry: &Entry,
    cell: Cell,
    around: &[Around],
    cancel: &AtomicBool,
) -> Result<Asked, GeneratorError> {
    match cell {
        Cell::Literals { literals, min_listed } => {
            pick(stepper, &literals, min_listed, form(entry), around, cancel)
        }
        Cell::Free => keyword_or_text(stepper, &[], 0.0, entry.limit, around, cancel),
        Cell::Any => {
            keyword_or_text(stepper, &["true", "false"], MIN_LISTED, entry.limit, around, cancel)
        }
    }
}

/// Lets the model pick one of `literals`, written in one of the ways of
/// `around`.
fn pick(
    stepper: &mut dyn Stepper,
    literals: &[String],
    min_listed: f32,
    form: Form,
    around: &[Around],
    cancel: &AtomicBool,
) -> Result<Asked, GeneratorError> {
    if let ([only], [way]) = (literals, around) {
        // One option: nothing to ask.
        stepper.fixed(&format!("{}{only}{}", way.lead, way.after));
        return Ok(Asked { literal: only.clone(), written: false, way: 0 });
    }
    let texts: Vec<String> = around
        .iter()
        .flat_map(|way| literals.iter().map(move |l| format!("{}{l}{}", way.lead, way.after)))
        .collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    match stepper.choose(&refs, min_listed, cancel)? {
        Picked::Listed(index) => {
            let literal = literals.get(index % literals.len()).cloned().ok_or_else(bad_pick)?;
            Ok(Asked { literal, written: false, way: index / literals.len() })
        }
        Picked::Unlisted { written } => {
            let (way, started) = finish_lead(stepper, around, &written);
            let after = around.get(way).map_or("", |a| a.after.as_str());
            let literal = write_unlisted(stepper, form, started, after, cancel)?;
            Ok(Asked { literal, written: true, way })
        }
    }
}

/// After an unlisted pick: which way of `around` the answer is on, with its
/// lead completed, and the start of the value that is already written. A
/// lead that is not decided yet (`:` alone fits both layouts) is taken as
/// the first way.
fn finish_lead<'w>(
    stepper: &mut dyn Stepper,
    around: &[Around],
    written: &'w str,
) -> (usize, &'w str) {
    let longest_first = {
        let mut ways: Vec<(usize, &Around)> = around.iter().enumerate().collect();
        ways.sort_by_key(|(_, way)| std::cmp::Reverse(way.lead.len()));
        ways
    };
    for (index, way) in longest_first {
        if let Some(started) = written.strip_prefix(way.lead) {
            return (index, started);
        }
    }
    let lead = around.first().map_or("", |way| way.lead);
    stepper.fixed(lead.strip_prefix(written).unwrap_or(lead));
    (0, "")
}

/// The model wrote a value that none of the options is. `started` is the
/// part of it already in the answer. Returns the literal; the text after it
/// is appended here.
fn write_unlisted(
    stepper: &mut dyn Stepper,
    form: Form,
    started: &str,
    after: &str,
    cancel: &AtomicBool,
) -> Result<String, GeneratorError> {
    match form {
        Form::Number => {
            let rest = stepper.write(Free::Number, NUMBER_CHARS, cancel)?;
            stepper.fixed(after);
            let literal = format!("{started}{rest}");
            Ok(if plain_decimal(&literal).is_some() { literal } else { "null".to_owned() })
        }
        Form::Quoted(limit) => {
            if started.is_empty() {
                stepper.fixed("\"");
            }
            write_quoted(
                stepper,
                started.strip_prefix('"').unwrap_or(started),
                limit,
                after,
                cancel,
            )
        }
    }
}

/// Lets the model write the content of a string after `content`, which is
/// already in the answer, and closes the string. Returns the whole literal.
fn write_quoted(
    stepper: &mut dyn Stepper,
    content: &str,
    limit: usize,
    after: &str,
    cancel: &AtomicBool,
) -> Result<String, GeneratorError> {
    let rest = stepper.write(Free::Text, limit, cancel)?;
    stepper.fixed(&format!("\"{after}"));
    Ok(format!("\"{content}{rest}\""))
}

/// Text, `null` or one of `keywords`. With keywords the entry accepts any
/// form, so a number the model writes instead is not reported as unlisted.
fn keyword_or_text(
    stepper: &mut dyn Stepper,
    keywords: &[&str],
    min_listed: f32,
    limit: usize,
    around: &[Around],
    cancel: &AtomicBool,
) -> Result<Asked, GeneratorError> {
    // Per way: the opening quote of a text, then `null` and the keywords.
    let words: Vec<&str> = std::iter::once("null").chain(keywords.iter().copied()).collect();
    let per_way = words.len() + 1;
    let texts: Vec<String> = around
        .iter()
        .flat_map(|way| {
            std::iter::once(format!("{}\"", way.lead))
                .chain(words.iter().map(move |word| format!("{}{word}{}", way.lead, way.after)))
        })
        .collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    match stepper.choose(&refs, min_listed, cancel)? {
        Picked::Listed(index) => {
            let way = index / per_way;
            let after = around.get(way).map_or("", |a| a.after.as_str());
            let literal = match (index % per_way).checked_sub(1) {
                None => write_quoted(stepper, "", limit, after, cancel)?,
                Some(word) => (*words.get(word).ok_or_else(bad_pick)?).to_owned(),
            };
            Ok(Asked { literal, written: false, way })
        }
        Picked::Unlisted { written } => {
            let (way, started) = finish_lead(stepper, around, &written);
            let after = around.get(way).map_or("", |a| a.after.as_str());
            let literal = write_unlisted(stepper, Form::Number, started, after, cancel)?;
            Ok(Asked { literal, written: false, way })
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::candidates::{DateMention, IdentMention, NumberMention, Position};
    use crate::concept::concept;
    use crate::schema::Field;
    use crate::solver::Triple;

    /// Follows an intended answer: the model always picks what the answer
    /// says next.
    struct Following {
        answer: String,
        at: usize,
        agree: bool,
        log: Vec<String>,
    }

    impl Following {
        fn new(answer: &str, agree: bool) -> Self {
            Self { answer: answer.to_owned(), at: 0, agree, log: Vec::new() }
        }

        fn rest(&self) -> &str {
            &self.answer[self.at..]
        }
    }

    impl Stepper for Following {
        fn fixed(&mut self, text: &str) {
            assert!(self.rest().starts_with(text), "{text:?} is not at {:?}", self.rest());
            self.at += text.len();
            self.log.push("fixed".to_owned());
        }

        fn choose(
            &mut self,
            options: &[&str],
            min_listed: f32,
            _cancel: &AtomicBool,
        ) -> Result<Picked, GeneratorError> {
            self.log.push(format!("choose {}", options.len()));
            if let Some(index) = options.iter().position(|option| self.rest().starts_with(option)) {
                self.at += options[index].len();
                return Ok(Picked::Listed(index));
            }
            assert!(min_listed > 0.0, "{:?} is not among {options:?}", self.rest());
            let quoted = options.iter().all(|option| option.starts_with('"'))
                && self.rest().starts_with('"');
            let written = if self.agree && quoted {
                self.at += 1;
                "\""
            } else {
                ""
            };
            Ok(Picked::Unlisted { written: written.to_owned() })
        }

        fn write(
            &mut self,
            free: Free,
            max_chars: usize,
            _cancel: &AtomicBool,
        ) -> Result<String, GeneratorError> {
            let rest = self.rest();
            let text: String = match free {
                Free::Text => {
                    let end = rest.find('"').unwrap_or(rest.len());
                    rest[..end].chars().take(max_chars).collect()
                }
                Free::Number => rest
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                    .collect(),
            };
            self.at += text.len();
            self.log.push(match free {
                Free::Text => format!("write text {max_chars}"),
                Free::Number => format!("write number {max_chars}"),
            });
            Ok(text)
        }
    }

    /// Fails at the first call.
    struct Cancelling;

    impl Stepper for Cancelling {
        fn fixed(&mut self, _text: &str) {}

        fn choose(
            &mut self,
            _options: &[&str],
            _min_listed: f32,
            _cancel: &AtomicBool,
        ) -> Result<Picked, GeneratorError> {
            Err(GeneratorError::Cancelled)
        }

        fn write(
            &mut self,
            _free: Free,
            _max_chars: usize,
            _cancel: &AtomicBool,
        ) -> Result<String, GeneratorError> {
            Err(GeneratorError::Cancelled)
        }
    }

    const COMPACT_INVOICE: &str = r#"{"rows":[{"Date":"2026-03-03","Invoice No":"BW-20418","Vendor":"Brightwater Office Supplies Ltd","Net":439.00,"VAT":87.80,"Total":526.80,"Currency":"GBP","Due Date":"2026-04-02"}]}"#;

    const SPACED_INVOICE: &str = r#"{"rows":[{"Date": "2026-03-03", "Invoice No": "BW-20418", "Vendor": "Brightwater Office Supplies Ltd", "Net": 439.00, "VAT": 87.80, "Total": 526.80, "Currency": "GBP", "Due Date": "2026-04-02"}]}"#;

    fn at() -> Position {
        Position { page: 0, line: 0, start: 0 }
    }

    fn date(day: u8, month: u8) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn number(literal: &str, percent: bool) -> NumberMention {
        NumberMention {
            at: at(),
            literal: literal.to_owned(),
            value: literal.parse().unwrap_or(0.0),
            percent,
        }
    }

    fn candidates(
        dates: &[Date],
        numbers: Vec<NumberMention>,
        idents: &[&str],
        currencies: &[&'static str],
    ) -> Candidates {
        Candidates {
            dates: dates
                .iter()
                .map(|&date| DateMention { at: at(), date, swapped: None })
                .collect(),
            numbers,
            idents: idents
                .iter()
                .map(|text| IdentMention { at: at(), text: (*text).to_owned() })
                .collect(),
            currencies: currencies.to_vec(),
            credit_note: false,
        }
    }

    fn invoice_candidates() -> Candidates {
        candidates(
            &[date(3, 3), date(2, 4)],
            vec![
                number("12", false),
                number("18.50", false),
                number("222.00", false),
                number("439.00", false),
                number("87.80", false),
                number("526.80", false),
                number("20", true),
            ],
            &["BW-20418", "TN-243"],
            &["GBP"],
        )
    }

    fn triple(net: &str, tax: &str, total: &str) -> Triple {
        Triple { net: net.to_owned(), tax: tax.to_owned(), total: total.to_owned() }
    }

    fn invoice_pairs() -> Vec<(Option<Date>, Option<Date>)> {
        vec![
            (Some(date(3, 3)), Some(date(2, 4))),
            (Some(date(3, 3)), None),
            (Some(date(2, 4)), None),
            (None, None),
        ]
    }

    fn invoice_solved() -> Solved {
        Solved {
            date_pairs: invoice_pairs(),
            triples: vec![
                triple("439.00", "87.80", "526.80"),
                triple("-439.00", "-87.80", "-526.80"),
            ],
            items: None,
        }
    }

    fn invoice_schema() -> Schema {
        Schema {
            fields: vec![
                Field::new("Date", Kind::Date),
                Field::new("Invoice No", Kind::Text),
                Field::new("Vendor", Kind::Text),
                Field::new("Net", Kind::Number),
                Field::new("VAT", Kind::Number),
                Field::new("Total", Kind::Number),
                Field::new("Currency", Kind::Text),
                Field::new("Due Date", Kind::Date),
            ],
            granularity: Granularity::PerDocument,
        }
    }

    fn item(first: &str, second: &str, amount: &str) -> ItemRow {
        ItemRow { first: first.to_owned(), second: second.to_owned(), amount: amount.to_owned() }
    }

    fn item_schema() -> Schema {
        Schema {
            fields: vec![
                Field::new("Invoice No", Kind::Text),
                Field::new("Description", Kind::Text),
                Field::new("Quantity", Kind::Number),
                Field::new("Unit Price", Kind::Number),
                Field::new("Amount", Kind::Number),
            ],
            granularity: Granularity::PerLineItem,
        }
    }

    /// Runs the answer `text` with a stepper that follows it. Returns the
    /// answer, the stepper's log and the pieces handed to `on_text`. The
    /// text, the pieces and the stepper's position must all agree with it.
    fn run(
        text: &str,
        schema: &Schema,
        granularity: Granularity,
        options: &Options,
        candidates: &Candidates,
        solved: &Solved,
        agree: bool,
    ) -> (Answer, Vec<String>, Vec<String>) {
        let mut following = Following::new(text, agree);
        let cancel = AtomicBool::new(false);
        let mut pieces: Vec<String> = Vec::new();
        let found = answer(
            &mut following,
            schema,
            granularity,
            options,
            "invoice.pdf",
            candidates,
            solved,
            &cancel,
            &mut |piece: &str| pieces.push(piece.to_owned()),
        )
        .unwrap();
        assert_eq!(following.at, text.len(), "the answer was not followed to its end");
        assert_eq!(found.text, text);
        assert_eq!(pieces.concat(), text);
        (found, following.log, pieces)
    }

    #[test]
    fn test_headers_have_their_concepts() {
        let expected = [
            ("Date", Concept::DocumentDate),
            ("Invoice No", Concept::DocumentNumber),
            ("Vendor", Concept::Vendor),
            ("Net", Concept::NetAmount),
            ("VAT", Concept::TaxAmount),
            ("Total", Concept::TotalAmount),
            ("Currency", Concept::Currency),
            ("Due Date", Concept::DueDate),
            ("Description", Concept::Description),
            ("Quantity", Concept::Quantity),
            ("Unit Price", Concept::UnitPrice),
            ("VAT rate", Concept::TaxRate),
            ("Counterparty", Concept::Counterparty),
        ];
        for (header, want) in expected {
            assert_eq!(concept(header), Some(want), "{header}");
        }
        assert_eq!(concept("Amount"), None);
        assert_eq!(concept("Notes"), None);
    }

    #[test]
    fn compact_invoice_asks_only_where_there_is_a_choice() {
        let (found, log, _) = run(
            COMPACT_INVOICE,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            &invoice_candidates(),
            &invoice_solved(),
            false,
        );
        assert!(found.unlisted.is_empty());
        // VAT and Total have one option left after the net amount: no choice.
        assert_eq!(
            log,
            [
                "fixed",
                "choose 12",
                "choose 3",
                "choose 2",
                "write text 2000",
                "fixed",
                "choose 2",
                "fixed",
                "fixed",
                "choose 2",
                "choose 2",
            ]
        );
    }

    #[test]
    fn spaced_invoice_uses_the_spaced_layout() {
        let (found, log, _) = run(
            SPACED_INVOICE,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            &invoice_candidates(),
            &invoice_solved(),
            false,
        );
        assert!(found.unlisted.is_empty());
        // The first value is offered in every layout: two dates or null, four times.
        assert_eq!(log[..2], ["fixed", "choose 12"]);
        assert!(
            found.text.contains("\"Date\": \"2026-03-03\", \"Invoice No\": "),
            "{}",
            found.text
        );
    }

    #[test]
    fn single_due_date_is_not_asked() {
        let schema = Schema {
            fields: vec![Field::new("Date", Kind::Date), Field::new("Due Date", Kind::Date)],
            granularity: Granularity::PerDocument,
        };
        let solved = Solved {
            date_pairs: vec![(Some(date(3, 3)), None), (None, None)],
            ..Solved::default()
        };
        let text = r#"{"rows":[{"Date":"2026-03-03","Due Date":null}]}"#;
        let (found, log, _) = run(
            text,
            &schema,
            Granularity::PerDocument,
            &Options::default(),
            &candidates(&[date(3, 3)], Vec::new(), &[], &[]),
            &solved,
            false,
        );
        assert!(found.unlisted.is_empty());
        assert_eq!(log, ["fixed", "choose 8", "fixed"]);
    }

    #[test]
    fn identifier_not_offered_is_written_by_the_model() {
        let schema = Schema {
            fields: vec![Field::new("Date", Kind::Date), Field::new("Invoice No", Kind::Text)],
            granularity: Granularity::PerDocument,
        };
        let text = r#"{"rows":[{"Date":"2026-03-03","Invoice No":"FT 2026/881"}]}"#;
        let cands = candidates(&[date(3, 3)], Vec::new(), &["2026/881", "4050-031"], &[]);
        for agree in [false, true] {
            let (found, _, _) = run(
                text,
                &schema,
                Granularity::PerDocument,
                &Options::default(),
                &cands,
                &Solved::default(),
                agree,
            );
            assert_eq!(found.unlisted, [(0, 1)], "agree {agree}");
        }
    }

    #[test]
    fn number_not_offered_is_written_by_the_model() {
        let text = r#"{"rows":[{"Date":"2026-03-03","Invoice No":"BW-20418","Vendor":"Brightwater Office Supplies Ltd","Net":-250.00,"VAT":47.50,"Total":297.50,"Currency":"GBP","Due Date":"2026-04-02"}]}"#;
        let cands = candidates(
            &[date(3, 3), date(2, 4)],
            vec![number("250.00", false), number("47.50", false), number("297.50", false)],
            &["BW-20418"],
            &["GBP"],
        );
        let solved = Solved { date_pairs: invoice_pairs(), ..Solved::default() };
        let (found, _, _) = run(
            text,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            &cands,
            &solved,
            false,
        );
        assert_eq!(found.unlisted, [(0, 3)]);
    }

    #[test]
    fn group_is_dropped_when_the_model_writes_its_date() {
        let text = r#"{"rows":[{"Date":"2026-05-05","Invoice No":"BW-20418","Vendor":"Brightwater Office Supplies Ltd","Net":439.00,"VAT":87.80,"Total":526.80,"Currency":"GBP","Due Date":"2026-03-03"}]}"#;
        let (found, _, _) = run(
            text,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            &invoice_candidates(),
            &invoice_solved(),
            false,
        );
        assert_eq!(found.unlisted, [(0, 0)]);
    }

    #[test]
    fn credit_note_takes_the_negative_triple() {
        let text = r#"{"rows":[{"Date":"2026-03-03","Invoice No":"BW-20418","Vendor":"Brightwater Office Supplies Ltd","Net":-439.00,"VAT":-87.80,"Total":-526.80,"Currency":"GBP","Due Date":"2026-04-02"}]}"#;
        let (found, _, _) = run(
            text,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            &invoice_candidates(),
            &invoice_solved(),
            false,
        );
        assert!(found.unlisted.is_empty());
    }

    fn item_solved(items: Vec<ItemRow>) -> Solved {
        Solved { items: Some(items), ..Solved::default() }
    }

    #[test]
    fn item_lines_repeat_the_invoice_number() {
        let text = r#"{"rows":[{"Invoice No":"HX-7741","Description":"Pipette set","Quantity":3,"Unit Price":412.00,"Amount":1236.00},{"Invoice No":"HX-7741","Description":"Filter tips","Quantity":10,"Unit Price":38.75,"Amount":387.50}]}"#;
        let solved =
            item_solved(vec![item("3", "412.00", "1236.00"), item("10", "38.75", "387.50")]);
        let (found, log, _) = run(
            text,
            &item_schema(),
            Granularity::PerLineItem,
            &Options::default(),
            &candidates(&[], Vec::new(), &["HX-7741"], &[]),
            &solved,
            false,
        );
        assert!(found.unlisted.is_empty());
        assert_eq!(
            log,
            [
                "fixed",
                "choose 8",
                "choose 2",
                "write text 120",
                "fixed",
                "choose 2",
                "fixed",
                "fixed",
                "fixed",
                "choose 2",
                "write text 120",
                "fixed",
                "choose 2",
                "fixed",
                "fixed",
            ]
        );
    }

    #[test]
    fn item_price_printed_first_is_read_the_other_way() {
        let text = r#"{"rows":[{"Invoice No":"HX-7741","Description":"Pipette set","Quantity":18,"Unit Price":18.00,"Amount":324.00}]}"#;
        let solved = item_solved(vec![item("18.00", "18", "324.00")]);
        let (found, _, _) = run(
            text,
            &item_schema(),
            Granularity::PerLineItem,
            &Options::default(),
            &candidates(&[], Vec::new(), &["HX-7741"], &[]),
            &solved,
            false,
        );
        assert!(found.unlisted.is_empty());
    }

    #[test]
    fn max_records_limits_the_item_rows() {
        let text = r#"{"rows":[{"Invoice No":"HX-7741","Description":"Pipette set","Quantity":3,"Unit Price":412.00,"Amount":1236.00}]}"#;
        let solved =
            item_solved(vec![item("3", "412.00", "1236.00"), item("10", "38.75", "387.50")]);
        let options = Options { max_records: 1, ..Options::default() };
        run(
            text,
            &item_schema(),
            Granularity::PerLineItem,
            &options,
            &candidates(&[], Vec::new(), &["HX-7741"], &[]),
            &solved,
            false,
        );
    }

    #[test]
    fn any_column_accepts_text_null_booleans_and_numbers() {
        let schema = Schema {
            fields: vec![Field::new("Notes", Kind::Any)],
            granularity: Granularity::PerDocument,
        };
        for value in ["\"urgent\"", "null", "true", "42"] {
            let text = format!("{{\"rows\":[{{\"Notes\":{value}}}]}}");
            let (found, _, _) = run(
                &text,
                &schema,
                Granularity::PerDocument,
                &Options::default(),
                &candidates(&[], Vec::new(), &[], &[]),
                &Solved::default(),
                false,
            );
            assert!(found.unlisted.is_empty(), "{value}");
        }
    }

    #[test]
    fn boolean_and_tax_rate_columns() {
        let schema = Schema {
            fields: vec![Field::new("Paid", Kind::Boolean), Field::new("VAT rate", Kind::Number)],
            granularity: Granularity::PerDocument,
        };
        let cands = candidates(
            &[],
            vec![number("7", true), number("19", true), number("12", false)],
            &[],
            &[],
        );
        let text = r#"{"rows":[{"Paid":true,"VAT rate":19}]}"#;
        let (found, _, _) = run(
            text,
            &schema,
            Granularity::PerDocument,
            &Options::default(),
            &cands,
            &Solved::default(),
            false,
        );
        assert!(found.unlisted.is_empty());
    }

    #[test]
    fn counterparty_becomes_the_party_keys() {
        let schema = Schema {
            fields: vec![Field::new("Counterparty", Kind::Text), Field::new("Date", Kind::Date)],
            granularity: Granularity::PerDocument,
        };
        let text = r#"{"rows":[{"_issuer":"Brightwater Office Supplies Ltd","_recipient":"Acme GmbH","Date":"2026-03-03"}]}"#;
        let (found, _, _) = run(
            text,
            &schema,
            Granularity::PerDocument,
            &Options::default(),
            &candidates(&[date(3, 3)], Vec::new(), &[], &[]),
            &Solved::default(),
            false,
        );
        assert!(found.unlisted.is_empty());
        assert!(!found.text.contains("Counterparty"));
    }

    #[test]
    fn description_is_written_up_to_120_characters() {
        let schema = Schema {
            fields: vec![Field::new("Description", Kind::Text)],
            granularity: Granularity::PerDocument,
        };
        let text = r#"{"rows":[{"Description":"Monthly service fee"}]}"#;
        let (_, log, _) = run(
            text,
            &schema,
            Granularity::PerDocument,
            &Options::default(),
            &candidates(&[], Vec::new(), &[], &[]),
            &Solved::default(),
            false,
        );
        assert!(log.contains(&"write text 120".to_owned()), "{log:?}");
    }

    #[test]
    fn nothing_offered_means_nulls_and_free_text() {
        let schema = Schema {
            fields: vec![
                Field::new("Date", Kind::Date),
                Field::new("Invoice No", Kind::Text),
                Field::new("Net", Kind::Number),
            ],
            granularity: Granularity::PerDocument,
        };
        let text = r#"{"rows":[{"Date":null,"Invoice No":"INV-7","Net":null}]}"#;
        let (found, log, _) = run(
            text,
            &schema,
            Granularity::PerDocument,
            &Options::default(),
            &candidates(&[], Vec::new(), &[], &[]),
            &Solved::default(),
            false,
        );
        assert!(found.unlisted.is_empty());
        assert_eq!(log, ["fixed", "choose 4", "choose 2", "write text 2000", "fixed", "fixed"]);
    }

    #[test]
    fn pieces_concatenate_to_the_text() {
        let (found, _, pieces) = run(
            COMPACT_INVOICE,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            &invoice_candidates(),
            &invoice_solved(),
            false,
        );
        // The start, then one piece per entry.
        assert_eq!(pieces.len(), 9);
        assert_eq!(pieces.concat(), found.text);
    }

    #[test]
    fn stepper_errors_are_returned() {
        let mut stepper = Cancelling;
        let cancel = AtomicBool::new(false);
        let result = answer(
            &mut stepper,
            &invoice_schema(),
            Granularity::PerDocument,
            &Options::default(),
            "invoice.pdf",
            &invoice_candidates(),
            &invoice_solved(),
            &cancel,
            &mut |_: &str| {},
        );
        assert!(matches!(result, Err(GeneratorError::Cancelled)));
    }

    #[test]
    fn applies_per_granularity() {
        let items = Solved { items: Some(Vec::new()), ..Solved::default() };
        let sheet = |headers: &[&str]| Schema {
            fields: headers.iter().map(|h| Field::new(*h, crate::infer_kind(h))).collect(),
            granularity: Granularity::Auto,
        };
        let lines = sheet(&["Invoice No", "Description", "Quantity", "Unit Price", "Amount"]);
        let options = Options::default();
        let applies = |schema: &Schema, granularity, solved: &Solved| {
            super::applies(schema, granularity, &options, solved)
        };
        assert!(applies(&lines, Granularity::PerDocument, &Solved::default()));
        assert!(applies(&lines, Granularity::PerDocument, &items));
        assert!(!applies(&lines, Granularity::PerLineItem, &Solved::default()));
        assert!(applies(&lines, Granularity::PerLineItem, &items));
        assert!(!applies(&lines, Granularity::Auto, &Solved::default()));
        assert!(!applies(&lines, Granularity::Auto, &items));
    }

    #[test]
    fn item_lines_need_a_clear_amount_column() {
        let items = Solved { items: Some(Vec::new()), ..Solved::default() };
        let options = Options::default();
        let clear = |headers: &[&str]| {
            let schema = Schema {
                fields: headers.iter().map(|h| Field::new(*h, crate::infer_kind(h))).collect(),
                granularity: Granularity::Auto,
            };
            applies(&schema, Granularity::PerLineItem, &options, &items)
        };
        assert!(clear(&["Description", "Quantity", "Unit Price", "Line total"]));
        assert!(clear(&["Description", "Quantity", "Unit Price", "Amount"]));
        assert!(clear(&["Description", "Quantity", "Unit Price", "Amount", "Total"]));
        assert!(clear(&["Description", "Quantity"]), "no amount column at all");
        // `Total` could be the line's or the document's.
        assert!(!clear(&["Description", "Quantity", "Unit Price", "Total"]));
        // Which of the two is the amount?
        assert!(!clear(&["Description", "Quantity", "Price", "Amount"]));
        // Without quantity and price nothing says that `Amount` is per line.
        assert!(!clear(&["Description", "Amount"]));
    }
}
