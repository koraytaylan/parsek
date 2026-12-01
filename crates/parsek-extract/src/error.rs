//! The crate's error type and the non-fatal findings attached to a result.

use std::error::Error as StdError;
use std::fmt;

use crate::generator::GeneratorError;

/// Why an extraction failed. Messages are user-presentable.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The schema has no fields: there is nothing to extract.
    EmptySchema,
    /// The document contains no text (for example a scanned PDF without a
    /// text layer).
    EmptyDocument,
    /// Not even the instructions plus the first lines of the document fit
    /// into the model's context window.
    DocumentTooLarge {
        /// Tokens needed for the smallest usable prompt plus the minimum
        /// output reserve.
        needed_tokens: usize,
        /// The model's context window.
        context_tokens: usize,
    },
    /// The generator failed.
    Generator(GeneratorError),
    /// The cancellation flag was set.
    Cancelled,
    /// The model's output could not be interpreted; the message says why.
    InvalidOutput(String),
    /// The output was valid but contained no usable values.
    NothingExtracted,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySchema => f.write_str(
                "The spreadsheet has no columns to fill. Add column headers to the sheet first.",
            ),
            Self::EmptyDocument => f.write_str(
                "The document contains no readable text. Scanned documents without a text \
                 layer are not supported.",
            ),
            Self::DocumentTooLarge { needed_tokens, context_tokens } => write!(
                f,
                "The document does not fit into the model's context window ({needed_tokens} \
                 tokens needed, {context_tokens} available). Choose a model with a larger \
                 context or reduce the number of columns."
            ),
            Self::Generator(err) => write!(f, "The model failed: {err}"),
            Self::Cancelled => f.write_str("Extraction was cancelled."),
            Self::InvalidOutput(message) => {
                write!(f, "The model produced an unusable answer: {message}")
            }
            Self::NothingExtracted => {
                f.write_str("The model found none of the spreadsheet's columns in the document.")
            }
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Generator(err) => Some(err),
            _ => None,
        }
    }
}

/// What a [`Warning`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WarningKind {
    /// Part of the document was left out to fit the context window.
    DocumentTruncated,
    /// The model's answer was cut off; trailing records may be missing.
    OutputTruncated,
    /// A value had the wrong form for its column and was left empty.
    InvalidValue,
    /// A text value was longer than allowed and was shortened.
    TextTruncated,
    /// A date lies outside the plausible range.
    ImplausibleDate,
    /// A value could not be found in the document text: it may be
    /// misread or invented.
    Unsupported,
    /// A record without any value was dropped.
    EmptyRecordDropped,
    /// More records than allowed (or than the granularity permits) were
    /// returned; the excess was dropped.
    TooManyRecords,
    /// Related values contradict each other (net + tax ≠ total, quantity ×
    /// unit price ≠ line amount, due date before the document date, a zero
    /// tax amount without a rate).
    Inconsistent,
    /// A value is possible but unlikely (a tax rate above 50 %).
    ImplausibleValue,
    /// The ledger owner matches neither (or both) of the document's parties,
    /// so counterparty and direction could not be decided.
    OwnerNotFound,
    /// The model wrote a date, number or identifier itself instead of
    /// picking one of those read from the document.
    Unlisted,
    /// A date is printed with a day and a month that could be either way
    /// round, and nothing else in the document settles the order.
    AmbiguousDate,
}

/// A non-fatal finding the user should look at before accepting the records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// What the warning is about.
    pub kind: WarningKind,
    /// Index into [`Extraction::records`](crate::Extraction::records), when
    /// the warning concerns one record.
    pub record: Option<usize>,
    /// Index into [`Schema::fields`](crate::Schema::fields), when the
    /// warning concerns one column.
    pub field: Option<usize>,
    /// User-presentable description.
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
