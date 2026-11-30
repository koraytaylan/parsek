//! How each column is asked for, constrained and filled.
//!
//! Prompt, grammar, validation and post-processing must agree on the same
//! per-column decisions; they are made once here:
//!
//! * the JSON key and the effective kind;
//! * the recognised concept;
//! * whether the column is **derived** (counterparty, direction): such
//!   columns are not asked for at all — the model gives the issuer's and the
//!   recipient's names under two reserved keys instead, and the column is
//!   filled in code (see `parties`);
//! * the longest text the column may hold. Summary-type columns get a bound
//!   a ledger cell should hold — 120 characters for a description, 40 for a
//!   category, status or payment method — enforced by the grammar and by
//!   validation alike.

use crate::Options;
use crate::concept::{Analysis, Concept, analyse};
use crate::grammar::MAX_REPETITION;
use crate::schema::{Schema, column_keys};
use crate::value::Kind;

/// Reserved key for the issuing company's name.
pub(crate) const ISSUER_KEY: &str = "_issuer";
/// Reserved key for the recipient's name.
pub(crate) const RECIPIENT_KEY: &str = "_recipient";
/// Longest party name.
pub(crate) const MAX_PARTY_CHARS: usize = 120;
/// Longest description summary.
const MAX_SUMMARY_CHARS: usize = 120;
/// Longest classification (category, status, payment method).
const MAX_CLASSIFICATION_CHARS: usize = 40;

/// The decisions for one column.
#[derive(Debug)]
pub(crate) struct Column {
    pub(crate) key: String,
    pub(crate) kind: Kind,
    pub(crate) analysis: Option<Analysis>,
    /// Filled in code from the parties; not asked for.
    pub(crate) derived: bool,
    /// Longest text value, in characters.
    pub(crate) max_chars: usize,
}

impl Column {
    pub(crate) fn concept(&self) -> Option<Concept> {
        self.analysis.as_ref().map(|a| a.concept)
    }
}

/// The decisions for a whole (effective) schema.
#[derive(Debug)]
pub(crate) struct Layout {
    pub(crate) columns: Vec<Column>,
    /// Whether the two party keys are asked for.
    pub(crate) parties: bool,
}

/// Lays out `schema`, which must already be the effective schema.
pub(crate) fn layout(schema: &Schema, options: &Options) -> Layout {
    let limit = options.max_text_chars_per_value.clamp(1, MAX_REPETITION);
    let columns: Vec<Column> = schema
        .fields
        .iter()
        .zip(column_keys(schema))
        .map(|(field, key)| {
            let analysis = analyse(&field.name);
            let concept = analysis.as_ref().map(|a| a.concept);
            let derived = field.kind == Kind::Text
                && matches!(concept, Some(Concept::Counterparty | Concept::Direction));
            let cap = match concept {
                Some(Concept::Description) => MAX_SUMMARY_CHARS,
                Some(Concept::Category | Concept::PaymentStatus | Concept::PaymentMethod) => {
                    MAX_CLASSIFICATION_CHARS
                }
                _ => limit,
            };
            Column { key, kind: field.kind, analysis, derived, max_chars: cap.min(limit) }
        })
        .collect();
    let parties = columns.iter().any(|c| c.derived);
    Layout { columns, parties }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Field, Granularity};

    #[test]
    fn derived_columns_and_caps() {
        let schema = Schema {
            fields: vec![
                Field::new("Supplier / Customer", Kind::Text),
                Field::new("Document type", Kind::Text),
                Field::new("Description", Kind::Text),
                Field::new("Category", Kind::Text),
                Field::new("Notes", Kind::Text),
                Field::new("Direction", Kind::Number),
            ],
            granularity: Granularity::PerDocument,
        };
        let layout = layout(&schema, &Options::default());
        let derived: Vec<bool> = layout.columns.iter().map(|c| c.derived).collect();
        assert_eq!(derived, [true, true, false, false, false, false]);
        let caps: Vec<usize> = layout.columns.iter().map(|c| c.max_chars).collect();
        assert_eq!(caps, [2000, 2000, 120, 40, 2000, 2000]);
        assert!(layout.parties);
        let small = Options { max_text_chars_per_value: 30, ..Options::default() };
        assert_eq!(super::layout(&schema, &small).columns[2].max_chars, 30);
        let plain = Schema {
            fields: vec![Field::new("Vendor", Kind::Text)],
            granularity: Granularity::Auto,
        };
        assert!(
            !super::layout(&plain, &Options::default()).parties,
            "vendor is asked for directly"
        );
    }
}
