//! Context-window budgeting.
//!
//! The prompt (system + document) and the output must share the model's
//! context window. The output reserve is estimated from the schema: tokens
//! per row from each column's key length and kind, times the number of rows
//! the granularity allows. One-row extractions get a generous reserve (twice
//! the estimate) because running out of output tokens loses the only row;
//! line-item extractions ask for room for `max_records` rows but settle for a
//! quarter of the context (at least four rows) when the document is long.
//!
//! If the whole document does not fit, text is dropped from the middle, where
//! invoices carry the least information — headers (vendor, number, date) live
//! on the first page and totals on the last:
//!
//! 1. page-wise: keep the first `k` pages and the last page, with the largest
//!    `k` that fits;
//! 2. line-wise: if even the first and last page do not fit, keep the top
//!    lines of the first page and the bottom lines of the last page (for a
//!    single page: its top and bottom), with the largest line count that
//!    fits.
//!
//! Every candidate is measured with [`Generator::prompt_tokens`] (exact, no
//! guessing about the tokenizer) and the largest fitting candidate is found
//! by binary search, so a document costs `O(log pages + log lines)`
//! tokenizer calls. Documents with more than 16 characters per context token
//! cannot fit and skip the full-document measurement.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::Options;
use crate::error::{Error, Warning, WarningKind};
use crate::generator::{Generator, GeneratorError};
use crate::grammar::MAX_REPETITION;
use crate::prompt::{PreparedDocument, Selection};
use crate::schema::{Granularity, Schema};
use crate::value::Kind;

/// Upper bound of the per-row token estimate.
const MAX_ROW_TOKENS: usize = 8192;
/// Tokens for the `{"rows":[` … `]}` envelope and end of generation.
const ENVELOPE_TOKENS: usize = 32;
/// A document longer than this many characters per context token is
/// assumed not to fit without measuring it.
const MAX_CHARS_PER_TOKEN: usize = 16;

/// The prompt and output budget for one document.
#[derive(Debug)]
pub(crate) struct Plan {
    /// The user message.
    pub(crate) user: String,
    /// Output token limit.
    pub(crate) max_tokens: u32,
    /// Expected output size in tokens, for progress reporting.
    pub(crate) expected_output_tokens: usize,
    /// Set when part of the document was left out.
    pub(crate) warning: Option<Warning>,
}

/// Estimated output tokens of one row: per column the key (about three
/// characters per token, plus quotes, colon and comma) and a typical value
/// of the column's kind.
pub(crate) fn row_tokens(schema: &Schema, keys: &[String], options: &Options) -> usize {
    let text_tokens = (options.max_text_chars_per_value / 4 + 2).min(20);
    let tokens: usize = schema
        .fields
        .iter()
        .zip(keys)
        .map(|(field, key)| {
            let value = match field.kind {
                Kind::Date => 7,
                Kind::Number => 6,
                Kind::Boolean => 2,
                Kind::Text => text_tokens,
                Kind::Any => text_tokens.min(12),
            };
            key.chars().count().div_ceil(3) + 3 + value
        })
        .sum();
    (tokens + 2).min(MAX_ROW_TOKENS)
}

/// Fits `document` into the context window next to `system` and the output
/// reserve.
///
/// # Errors
///
/// [`Error::DocumentTooLarge`] when not even the instructions plus one line
/// of the document fit, [`Error::Cancelled`] when `cancel` is set between
/// measurements, [`Error::Generator`] when tokenisation fails.
pub(crate) fn plan(
    generator: &mut dyn Generator,
    system: &str,
    document: &PreparedDocument,
    row_tokens: usize,
    granularity: Granularity,
    options: &Options,
    cancel: &AtomicBool,
) -> Result<Plan, Error> {
    let context = generator.context_tokens();
    let line_items = granularity == Granularity::PerLineItem;
    let reserve_full = if line_items {
        row_tokens
            .saturating_mul(options.max_records.clamp(1, MAX_REPETITION))
            .saturating_add(ENVELOPE_TOKENS)
    } else {
        row_tokens * 2 + ENVELOPE_TOKENS
    };
    let reserve_min = if line_items {
        reserve_full.min((row_tokens * 4 + ENVELOPE_TOKENS).max(context / 4))
    } else {
        reserve_full
    };
    let expected_output_tokens =
        if line_items { row_tokens * 10 } else { row_tokens } + ENVELOPE_TOKENS / 2;

    let mut measure = |selection: Selection| -> Result<(String, usize), Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let user = document.render(selection);
        let tokens = generator.prompt_tokens(system, &user).map_err(generator_error)?;
        log::debug!("prompt for {selection:?}: {tokens} tokens");
        Ok((user, tokens))
    };
    let fits = |tokens: usize| tokens.saturating_add(reserve_min) <= context;
    let finish = |user: String, tokens: usize, warning: Option<Warning>| {
        let max_tokens = reserve_full.min(context.saturating_sub(tokens));
        Plan {
            user,
            max_tokens: u32::try_from(max_tokens).unwrap_or(u32::MAX),
            expected_output_tokens,
            warning,
        }
    };

    if document.text_len() <= context.saturating_mul(MAX_CHARS_PER_TOKEN) {
        let (user, tokens) = measure(Selection::All)?;
        if fits(tokens) {
            return Ok(finish(user, tokens, None));
        }
    }

    let pages = document.page_count();
    if pages >= 3 {
        let (user, tokens) = measure(Selection::FirstPages(1))?;
        if fits(tokens) {
            let mut best = (1, user, tokens);
            let (mut lo, mut hi) = (2, pages - 2);
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let (user, tokens) = measure(Selection::FirstPages(mid))?;
                if fits(tokens) {
                    best = (mid, user, tokens);
                    lo = mid + 1;
                } else {
                    hi = mid - 1;
                }
            }
            let (kept, user, tokens) = best;
            let message = pages_message(kept, pages);
            return Ok(finish(user, tokens, Some(truncation_warning(message))));
        }
    }

    let head_available = document.head_units().len();
    let tail_available = document.tail_units().len();
    let single = pages == 1;
    let total = if single { head_available } else { head_available + tail_available };
    let (mut best, mut needed) = (None, 0);
    let (mut lo, mut hi) = (1, total);
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let (head, tail) = split_lines(mid, single, head_available, tail_available);
        let (user, tokens) = measure(Selection::Lines { head, tail })?;
        if fits(tokens) {
            best = Some((head, tail, user, tokens));
            lo = mid + 1;
        } else {
            needed = tokens;
            hi = mid - 1;
        }
    }
    let Some((head, tail, user, tokens)) = best else {
        return Err(Error::DocumentTooLarge {
            needed_tokens: needed.saturating_add(reserve_min),
            context_tokens: context,
        });
    };
    let message = lines_message(head, tail, total, pages);
    Ok(finish(user, tokens, Some(truncation_warning(message))))
}

/// Splits `kept` units between the top of the first page and the bottom of
/// the last page, half and half where the pages allow it.
fn split_lines(
    kept: usize,
    single: bool,
    head_available: usize,
    tail_available: usize,
) -> (usize, usize) {
    if single {
        let head = kept.div_ceil(2);
        (head, kept - head)
    } else {
        let head = kept.div_ceil(2).min(head_available);
        let tail = (kept - head).min(tail_available);
        ((kept - tail).min(head_available), tail)
    }
}

fn pages_message(kept: usize, pages: usize) -> String {
    if kept + 1 == pages - 1 {
        format!(
            "Page {} of {pages} was left out because the document is too long for the model's \
             context window. Values that appear only on that page are missing.",
            kept + 1
        )
    } else {
        format!(
            "Pages {}–{} of {pages} were left out because the document is too long for the \
             model's context window. Values that appear only on those pages are missing.",
            kept + 1,
            pages - 1
        )
    }
}

fn lines_message(head: usize, tail: usize, total: usize, pages: usize) -> String {
    let mut message = String::from("The document is too long for the model's context window: ");
    if pages == 1 {
        let _ = write!(
            message,
            "only its first {head} and last {tail} lines were used ({} lines left out).",
            total - head - tail
        );
    } else {
        let _ = write!(
            message,
            "only the first {head} lines of page 1 and the last {tail} lines of page {pages} \
             were used"
        );
        if pages > 2 {
            let _ = write!(message, ", pages 2–{} were left out", pages - 1);
        }
        message.push('.');
    }
    message.push_str(" Values that appear only in the omitted text are missing.");
    message
}

fn truncation_warning(message: String) -> Warning {
    Warning { kind: WarningKind::DocumentTruncated, record: None, field: None, message }
}

/// Maps a generator error to the crate error, keeping cancellation distinct.
pub(crate) fn generator_error(err: GeneratorError) -> Error {
    match err {
        GeneratorError::Cancelled => Error::Cancelled,
        other => Error::Generator(other),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::Document;
    use crate::generator::{GenerateRequest, Generated};
    use crate::schema::{Field, column_keys};

    /// One token per four bytes of the templated prompt, counting calls.
    struct Fake {
        context: usize,
        calls: usize,
    }

    impl Generator for Fake {
        fn context_tokens(&self) -> usize {
            self.context
        }
        fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
            self.calls += 1;
            Ok((system.len() + user.len()).div_ceil(4) + 8)
        }
        fn generate(
            &mut self,
            _: &GenerateRequest<'_>,
            _: &AtomicBool,
            _: &mut dyn FnMut(&str),
        ) -> Result<Generated, GeneratorError> {
            unreachable!()
        }
    }

    fn prepared(pages: &[String]) -> PreparedDocument {
        PreparedDocument::new(&Document { name: "doc.pdf", pages }).unwrap()
    }

    fn run(
        context: usize,
        pages: &[String],
        granularity: Granularity,
    ) -> (Result<Plan, Error>, usize) {
        let mut fake = Fake { context, calls: 0 };
        let doc = prepared(pages);
        let result = plan(
            &mut fake,
            "S".repeat(400).as_str(),
            &doc,
            40,
            granularity,
            &Options::default(),
            &AtomicBool::new(false),
        );
        (result, fake.calls)
    }

    fn page(n: usize, lines: usize) -> String {
        let mut out = String::new();
        for i in 0..lines {
            let _ = writeln!(out, "page {n} line {i} with some text");
        }
        out
    }

    #[test]
    fn whole_document_fits() {
        let pages = vec![page(1, 10), page(2, 10)];
        let (plan, calls) = run(4000, &pages, Granularity::PerDocument);
        let plan = plan.unwrap();
        assert_eq!(calls, 1);
        assert!(plan.warning.is_none());
        assert_eq!(plan.max_tokens, 40 * 2 + 32);
        assert!(plan.user.contains("page 2 line 9"));
    }

    #[test]
    fn line_items_reserve_is_bounded_by_context() {
        let pages = vec![page(1, 10)];
        let (plan, _) = run(4000, &pages, Granularity::PerLineItem);
        let plan = plan.unwrap();
        let prompt = (400 + plan.user.len()).div_ceil(4) + 8;
        assert_eq!(plan.max_tokens as usize, 4000 - prompt, "takes all remaining context");
    }

    #[test]
    fn middle_pages_are_dropped_first() {
        let pages: Vec<String> = (1..=9).map(|n| page(n, 20)).collect();
        // Each page is about 180 tokens; room for about four pages.
        let (plan, calls) = run(1000, &pages, Granularity::PerDocument);
        let plan = plan.unwrap();
        assert!(plan.user.contains("page 1 line 0") && plan.user.contains("page 9 line 19"));
        assert!(plan.user.contains("<<<PAGES 5-8 OMITTED>>>"), "{}", plan.user);
        let warning = plan.warning.unwrap();
        assert_eq!(warning.kind, WarningKind::DocumentTruncated);
        assert!(warning.message.starts_with("Pages 5–8 of 9 were left out"), "{}", warning.message);
        assert!(calls <= 1 + 1 + 3, "{calls} tokenizer calls");
        let tokens = |user: &str| (400 + user.len()).div_ceil(4) + 8;
        assert!(tokens(&plan.user) + 112 <= 1000);
        let one_more = prepared(&pages).render(Selection::FirstPages(5));
        assert!(tokens(&one_more) + 112 > 1000, "the largest fitting prefix is kept");
    }

    #[test]
    fn falls_back_to_lines() {
        let pages: Vec<String> = (1..=4).map(|n| page(n, 60)).collect();
        let (plan, calls) = run(700, &pages, Granularity::PerDocument);
        let plan = plan.unwrap();
        let warning = plan.warning.unwrap();
        assert!(warning.message.contains("only the first"), "{}", warning.message);
        assert!(warning.message.contains("pages 2–3 were left out"));
        assert!(plan.user.contains("page 1 line 0") && plan.user.contains("page 4 line 59"));
        assert!(!plan.user.contains("page 2 line"));
        assert!(calls <= 2 + 1 + 9, "{calls}");
        let used = (400 + plan.user.len()).div_ceil(4) + 8;
        assert!(used + 112 <= 700);
        // Maximal: one more line would not fit.
        assert!(used + 112 + 10 > 700, "{used}");
    }

    #[test]
    fn single_page_keeps_top_and_bottom() {
        let pages = vec![page(1, 200)];
        let (plan, _) = run(800, &pages, Granularity::PerDocument);
        let plan = plan.unwrap();
        assert!(plan.user.contains("page 1 line 0 ") && plan.user.contains("page 1 line 199"));
        assert!(plan.user.contains("<<<LINES OMITTED>>>"));
        assert!(plan.warning.unwrap().message.contains("lines left out"));
    }

    #[test]
    fn huge_single_line_is_split() {
        let pages = vec!["x".repeat(100_000)];
        let (plan, _) = run(2000, &pages, Granularity::PerDocument);
        let plan = plan.unwrap();
        assert!(plan.user.len() > 4000 && plan.user.len() < 8000);
    }

    #[test]
    fn too_large() {
        let pages = vec![page(1, 5)];
        let (plan, _) = run(150, &pages, Granularity::PerDocument);
        let err = plan.unwrap_err();
        assert!(matches!(err, Error::DocumentTooLarge { context_tokens: 150, .. }), "{err:?}");
        assert!(err.to_string().contains("larger context"));
    }

    #[test]
    fn cancellation_between_measurements() {
        let mut fake = Fake { context: 4000, calls: 0 };
        let doc = prepared(&[page(1, 3)]);
        let result = plan(
            &mut fake,
            "S",
            &doc,
            40,
            Granularity::PerDocument,
            &Options::default(),
            &AtomicBool::new(true),
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(fake.calls, 0);
    }

    #[test]
    fn row_estimate_depends_on_kinds_and_is_bounded() {
        let schema = Schema {
            fields: vec![
                Field::new("Date", Kind::Date),
                Field::new("Paid", Kind::Boolean),
                Field::new("Vendor", Kind::Text),
            ],
            granularity: Granularity::PerDocument,
        };
        let keys = column_keys(&schema);
        assert_eq!(
            row_tokens(&schema, &keys, &Options::default()),
            (2 + 3 + 7) + (2 + 3 + 2) + (2 + 3 + 20) + 2
        );
        let wide = Schema {
            fields: vec![Field::new("x".repeat(100), Kind::Text); 1000],
            granularity: Granularity::PerDocument,
        };
        assert_eq!(row_tokens(&wide, &column_keys(&wide), &Options::default()), MAX_ROW_TOKENS);
    }
}
