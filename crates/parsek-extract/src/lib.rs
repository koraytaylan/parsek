//! Schema-guided extraction of structured records from document text.
//!
//! Given the text of an invoice or bill and the columns of a spreadsheet,
//! [`extract`] produces typed [`Record`]s, one per document or one per line
//! item, ready to be appended to the sheet. The column headers *are* the
//! schema; nothing else is configured.
//!
//! # Design
//!
//! The crate is pure, deterministic logic around a [`Generator`] (a language
//! model behind a trait), so every step is testable with a scripted fake:
//!
//! 0. **Concepts** ([`concept`], [`infer_kind`]): well-known invoice columns
//!    (net, tax, total, due date, invoice number, …) are recognised from
//!    their headers in eight languages; untyped columns get the concept's
//!    kind and every recognised column a short hint in the prompt.
//! 1. **Prompt** ([`system_prompt`]): a system message with the rules and
//!    the columns, identical for every document of a session (so its KV
//!    cache can be reused), and a user message with only the document,
//!    sanitised and delimited as untrusted data.
//! 2. **Grammar** ([`grammar`]): a llama.cpp GBNF grammar that forces
//!    `{"rows":[…]}` with every column as a key, in order, and every value in
//!    the shape of its column's [`Kind`].
//! 3. **Budget**: the prompt is measured with the generator's tokenizer;
//!    an output reserve is estimated from the schema; documents that do not
//!    fit lose middle pages first, then middle lines, with a [`Warning`].
//! 4. **Stepwise answer** (when the document is not shortened and
//!    [`Generator::steps`] is implemented): code reads the dates, numbers and
//!    identifiers the text offers, applies the bookkeeping rules and writes the
//!    JSON itself, every value with one possibility left included. Through a
//!    [`Stepper`] the model only picks among the offered values, writes free
//!    text, or writes a value of its own, which is then flagged. Otherwise the
//!    model writes the whole answer as in step 5.
//! 5. **Generation** with streaming [progress](extract) and cancellation.
//! 6. **Validation**: strict JSON (with salvage of truncated answers),
//!    per-kind parsing and normalisation, placeholder and length handling,
//!    date plausibility, a **grounding check** that flags numbers, dates
//!    and identifiers not printed in the document, and a **consistency
//!    check** that flags related values contradicting each other (net + tax
//!    ≠ total, quantity × unit price ≠ line amount, due before issue date).
//!    A date printed with a day and a month that could be either way round
//!    is flagged whichever way it was read.
//!
//! Values have one canonical text form ([`canonical`]) and a lenient inverse
//! for human edits ([`parse_canonical`]).
//!
//! Same inputs and same generator output give the same result: no clocks,
//! no randomness, no global state.
//!
//! # Example
//!
//! ```
//! use std::sync::atomic::AtomicBool;
//! use parsek_extract::{
//!     Document, Field, GenerateRequest, Generated, Generator, GeneratorError, Granularity,
//!     Kind, Options, Schema, Value, canonical, extract,
//! };
//!
//! /// A stand-in for a real model: answers with a fixed text.
//! struct Scripted(&'static str);
//!
//! impl Generator for Scripted {
//!     fn context_tokens(&self) -> usize {
//!         4096
//!     }
//!     fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
//!         Ok((system.len() + user.len()) / 4)
//!     }
//!     fn generate(
//!         &mut self,
//!         _request: &GenerateRequest<'_>,
//!         _cancel: &AtomicBool,
//!         on_text: &mut dyn FnMut(&str),
//!     ) -> Result<Generated, GeneratorError> {
//!         on_text(self.0);
//!         Ok(Generated { text: self.0.to_owned(), truncated: false })
//!     }
//! }
//!
//! let schema = Schema {
//!     fields: vec![
//!         Field::new("Date", Kind::Date),
//!         Field::new("Vendor", Kind::Text),
//!         Field::new("Total", Kind::Number),
//!     ],
//!     granularity: Granularity::Auto,
//! };
//! let pages = vec!["Acme Supplies Ltd\nInvoice date: 31.01.2026\nTotal due: 1.234,50 EUR".to_owned()];
//! let document = Document { name: "acme.pdf", pages: &pages };
//! let mut model =
//!     Scripted(r#"{"rows":[{"Date":"2026-01-31","Vendor":"Acme Supplies Ltd","Total":1234.5}]}"#);
//!
//! let extraction = extract(
//!     &document,
//!     &schema,
//!     &mut model,
//!     &Options::default(),
//!     &AtomicBool::new(false),
//!     &mut |_progress| {},
//! )?;
//!
//! assert_eq!(extraction.granularity, Granularity::PerDocument);
//! let row: Vec<String> = extraction.records[0].values.iter().map(canonical).collect();
//! assert_eq!(row, ["2026-01-31", "Acme Supplies Ltd", "1234.5"]);
//! assert!(extraction.warnings.is_empty());
//! # Ok::<(), parsek_extract::Error>(())
//! ```

mod budget;
mod candidates;
mod concept;
mod consistency;
mod currency;
mod dates;
mod error;
#[cfg(test)]
mod gbnf;
mod generator;
mod grammar;
mod grounding;
mod json;
mod language;
mod layout;
mod output;
mod parties;
mod prompt;
mod schema;
mod solver;
mod stepwise;
mod text;
mod value;

use std::sync::atomic::{AtomicBool, Ordering};

pub use concept::{Concept, concept, infer_kind};
pub use error::{Error, Warning, WarningKind};
pub use generator::{Free, GenerateRequest, Generated, Generator, GeneratorError, Picked, Stepper};
pub use grammar::grammar;
pub use parties::Parties;
pub use prompt::{system_prompt, system_prompt_with};
pub use schema::{Field, Granularity, Schema, resolve_granularity};
pub use value::{Date, Kind, ParseError, Value, canonical, parse_canonical};

use candidates::Candidates;
use grounding::Evidence;
use output::Validator;
use prompt::PreparedDocument;
use schema::{column_keys, effective_schema};

/// A document to extract from.
#[derive(Clone, Copy, Debug)]
pub struct Document<'a> {
    /// The file name: a useful hint to the model and the value of "source
    /// file" columns.
    pub name: &'a str,
    /// The text of each page, in order.
    pub pages: &'a [String],
}

/// One extracted row: exactly one value per schema field, in schema order.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The values, `schema.fields.len()` of them.
    pub values: Vec<Value>,
}

/// Context and limits for one extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// The ledger owner's name (person or company), if known. Decides, in
    /// code, who the counterparty of a document is and whether it is incoming
    /// or outgoing (see [`depends_on_owner`]); without it, documents are
    /// assumed received from their issuer and the direction stays empty. It
    /// never reaches the model.
    pub owner: Option<String>,
    /// Maximum number of records per document (line items). Values are
    /// clamped to `1..=2000`. Default 200.
    pub max_records: usize,
    /// Maximum length of a text value in characters; longer text is
    /// shortened with a warning. The grammar enforces at most 2000. Default
    /// 2000.
    pub max_text_chars_per_value: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { owner: None, max_records: 200, max_text_chars_per_value: 2000 }
    }
}

/// The result of [`extract`].
#[derive(Clone, Debug, PartialEq)]
pub struct Extraction {
    /// The records, at least one.
    pub records: Vec<Record>,
    /// The granularity used; never [`Granularity::Auto`].
    pub granularity: Granularity,
    /// Findings the user should review: omitted document text, cut-off
    /// output, invalid or unsupported values, …. Empty for a clean
    /// extraction.
    pub warnings: Vec<Warning>,
    /// The document's issuer and recipient as read by the model, one entry
    /// per record, when the schema has counterparty or direction columns
    /// ([`depends_on_owner`]); empty entries otherwise. Kept so that
    /// [`apply_owner`] can recompute those columns without the model.
    pub parties: Vec<Parties>,
}

/// Approximate characters per output token, to turn the streamed text
/// length into progress.
const CHARS_PER_TOKEN: usize = 3;

/// Extracts records matching `schema` from `document` with `generator`.
///
/// `progress` receives values in `0.0..=1.0`, never decreasing: `0.05` once
/// the prompt is ready, then a value derived from the streamed output length
/// against the expected output size (staying below `0.95`), and `1.0` on
/// success. `cancel` is checked before every tokenizer call, passed to the
/// generator, and checked after generation.
///
/// # Errors
///
/// * [`Error::EmptySchema`] — `schema` has no fields;
/// * [`Error::EmptyDocument`] — no page contains text;
/// * [`Error::DocumentTooLarge`] — not even a shortened document fits the
///   context window;
/// * [`Error::Cancelled`] — `cancel` was set;
/// * [`Error::Generator`] — the generator failed;
/// * [`Error::InvalidOutput`] — the answer is not usable JSON, or was cut off
///   before the first complete row;
/// * [`Error::NothingExtracted`] — no row with at least one value remained.
pub fn extract(
    document: &Document<'_>,
    schema: &Schema,
    generator: &mut dyn Generator,
    options: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Extraction, Error> {
    if schema.fields.is_empty() {
        return Err(Error::EmptySchema);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let mut prepared = PreparedDocument::new(document)?;
    let schema = &*effective_schema(schema);
    if schema.fields.iter().any(|f| f.kind == Kind::Date) {
        prepared.show_iso_dates();
    }
    let granularity = resolve_granularity(schema);
    let keys = column_keys(schema);
    let mut reporter = Progress { started: false, last: 0.0, sink: progress };
    reporter.report(0.0);

    let system = system_prompt_with(schema, granularity, options);
    let row_tokens = budget::row_tokens(schema, &keys, options);
    let plan =
        budget::plan(generator, &system, &prepared, row_tokens, granularity, options, cancel)?;
    log::debug!(
        "extracting {:?} with {} output tokens, expecting about {}",
        document.name,
        plan.max_tokens,
        plan.expected_output_tokens
    );
    reporter.report(0.05);

    #[allow(clippy::cast_precision_loss, reason = "progress needs no precision")]
    let expected_chars = (plan.expected_output_tokens.max(1) * CHARS_PER_TOKEN) as f32;
    let mut streamed = 0usize;
    let mut on_text = |piece: &str| {
        streamed += piece.len();
        #[allow(clippy::cast_precision_loss, reason = "progress needs no precision")]
        let x = streamed as f32 / expected_chars;
        reporter.report((0.05 + 0.9 * x / (x + 0.25)).min(0.949));
    };
    // A shortened document is answered the classic way: the stepwise answer
    // offers values from the whole document, also from what the model cannot
    // see.
    let candidates = Candidates::new(prepared.pages());
    let stepped = if plan.warning.is_none() {
        let asked = Asked { system: &system, user: &plan.user, schema, granularity, options };
        stepwise_answer(generator, &asked, &prepared, &candidates, cancel, &mut on_text)?
    } else {
        None
    };
    let (generated, unlisted) = if let Some(answer) = stepped {
        (Generated { text: answer.text, truncated: false }, answer.unlisted)
    } else {
        let grammar = grammar(schema, granularity, options);
        let request = GenerateRequest {
            system: &system,
            user: &plan.user,
            grammar: &grammar,
            max_tokens: plan.max_tokens,
        };
        let generated =
            generator.generate(&request, cancel, &mut on_text).map_err(budget::generator_error)?;
        (generated, Vec::new())
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    log::debug!(
        "model answered with {} bytes (truncated: {})",
        generated.text.len(),
        generated.truncated
    );

    let raw = output::parse(&generated.text, generated.truncated)?;
    let answered_rows = raw.rows.len();
    let evidence = Evidence::new(prepared.pages(), document.name);
    let validator = Validator::new(schema, &keys, granularity, options, evidence.latest_year());
    let validated = validator.validate(raw);
    let (mut records, parties) = (validated.records, validated.parties);
    consistency::normalise_currencies(&mut records, schema);
    if records.is_empty() {
        return Err(Error::NothingExtracted);
    }
    let mut warnings: Vec<Warning> = plan.warning.into_iter().collect();
    warnings.extend(validated.warnings);
    // Row numbers of the answer are record numbers only when no row was
    // left out.
    if records.len() == answered_rows {
        warnings.extend(unlisted.into_iter().map(|(record, field)| Warning {
            kind: WarningKind::Unlisted,
            record: Some(record),
            field: Some(field),
            message: validator.located(
                record,
                field,
                "the model wrote this value itself; it is not one of the values read from \
                 the document. Please check it.",
            ),
        }));
    }
    warnings.extend(parties::derive(&mut records, &parties, schema, options.owner.as_deref()));
    warnings.extend(evidence.check(&records, &validator));
    warnings.extend(open_date_warnings(&records, &candidates, &validator));
    let due_currency = consistency::due_currency(prepared.pages());
    warnings.extend(consistency::check(&records, schema, granularity, &validator, due_currency));
    reporter.report(1.0);
    Ok(Extraction { records, granularity, warnings, parties })
}

/// What the model is asked for one document.
struct Asked<'a> {
    system: &'a str,
    user: &'a str,
    schema: &'a Schema,
    granularity: Granularity,
    options: &'a Options,
}

/// The stepwise answer, or `None` when the document or the generator calls
/// for the classic one.
fn stepwise_answer(
    generator: &mut dyn Generator,
    asked: &Asked<'_>,
    prepared: &PreparedDocument,
    candidates: &Candidates,
    cancel: &AtomicBool,
    on_text: &mut dyn FnMut(&str),
) -> Result<Option<stepwise::Answer>, Error> {
    let solved = solver::solve(candidates);
    if !stepwise::applies(asked.schema, asked.granularity, asked.options, &solved) {
        return Ok(None);
    }
    let Some(mut stepper) =
        generator.steps(asked.system, asked.user).map_err(budget::generator_error)?
    else {
        return Ok(None);
    };
    stepwise::answer(
        &mut *stepper,
        asked.schema,
        asked.granularity,
        asked.options,
        prepared.name(),
        candidates,
        &solved,
        cancel,
        on_text,
    )
    .map(Some)
    .map_err(budget::generator_error)
}

/// Warnings for date values the document prints with day and month that
/// could be either way round (`03/04/2026`), unless the same date is also
/// printed in a way that leaves no doubt. Whichever reading was taken, the
/// document does not say that it is the right one, and no other check can
/// tell. A date repeated on several rows is reported once per column.
fn open_date_warnings(
    records: &[Record],
    candidates: &Candidates,
    validator: &Validator<'_>,
) -> Vec<Warning> {
    let certain =
        |date: Date| candidates.dates.iter().any(|m| m.swapped.is_none() && m.date == date);
    let other_reading = |date: Date| {
        candidates.dates.iter().find_map(|m| match m.swapped {
            Some(swapped) if m.date == date => Some(swapped),
            Some(swapped) if swapped == date => Some(m.date),
            _ => None,
        })
    };
    let mut warnings = Vec::new();
    let mut reported: Vec<(usize, Date)> = Vec::new();
    for (record, row) in records.iter().enumerate() {
        for (field, value) in row.values.iter().enumerate() {
            if let Value::Date(date) = *value
                && !certain(date)
                && let Some(other) = other_reading(date)
                && !reported.contains(&(field, date))
            {
                reported.push((field, date));
                let message = format!(
                    "the document prints this date with a day and a month that could be either \
                     way round; it could also be {other}. Please check it."
                );
                warnings.push(Warning {
                    kind: WarningKind::AmbiguousDate,
                    record: Some(record),
                    field: Some(field),
                    message: validator.located(record, field, &message),
                });
            }
        }
    }
    warnings
}

/// `true` when [`Options::owner`] affects the result for `schema`: the
/// schema has a counterparty or direction column. The owner never changes
/// the prompt or the grammar; it only decides, in code, which party is the
/// counterparty and which way the document goes. So when the owner changes,
/// a caller does not need the model again: [`apply_owner`] recomputes those
/// columns from [`Extraction::parties`].
pub fn depends_on_owner(schema: &Schema) -> bool {
    layout::layout(&effective_schema(schema), &Options::default()).parties
}

/// Recomputes the counterparty and direction columns of `extraction` for
/// `owner` (the same rules `extract` applies; see [`Options::owner`]), and
/// replaces its [`WarningKind::OwnerNotFound`] warnings. `schema` must be
/// the schema the extraction was made with. Does nothing when
/// [`depends_on_owner`] is `false`.
pub fn apply_owner(extraction: &mut Extraction, schema: &Schema, owner: Option<&str>) {
    let schema = &*effective_schema(schema);
    extraction.warnings.retain(|w| w.kind != WarningKind::OwnerNotFound);
    let warnings = parties::derive(&mut extraction.records, &extraction.parties, schema, owner);
    extraction.warnings.extend(warnings);
}

/// Forwards progress values, keeping them monotonic and dropping
/// increments too small to show.
struct Progress<'a> {
    started: bool,
    last: f32,
    sink: &'a mut dyn FnMut(f32),
}

impl Progress<'_> {
    fn report(&mut self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        if !self.started || value >= self.last + 0.001 || (value >= 1.0 && self.last < 1.0) {
            self.started = true;
            self.last = value;
            (self.sink)(value);
        }
    }
}
