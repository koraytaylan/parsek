//! The seam between extraction logic and the language-model runtime.
//!
//! Extraction is pure, deterministic logic; everything that touches a model
//! sits behind [`Generator`]. The application implements it on top of
//! llama.cpp, tests implement it with scripted fakes.

use std::error::Error as StdError;
use std::fmt;
use std::sync::atomic::AtomicBool;

/// A text generator: a chat model with a tokenizer, a context window and
/// grammar-constrained sampling.
///
/// # Contract for implementors
///
/// * Determinism: sample greedily (temperature 0) or with a fixed seed, so
///   the same request always yields the same text. Extraction itself is
///   deterministic, so this makes whole runs reproducible.
/// * The `system` and `user` texts are templated with the model's chat
///   template as a system and a user message, followed by the assistant
///   turn's opening. [`Generator::prompt_tokens`] must count exactly the
///   tokens [`Generator::generate`] would feed for the same texts.
/// * The system message is identical for every document of a session, so
///   implementations should reuse its KV cache across calls.
/// * [`GenerateRequest::grammar`] is a GBNF grammar (start rule `root`) in
///   llama.cpp syntax; sampling must be constrained by it.
/// * `cancel` is polled between tokens; when it is set, stop and return
///   [`GeneratorError::Cancelled`].
pub trait Generator {
    /// Size of the context window in tokens (prompt plus output).
    fn context_tokens(&self) -> usize;

    /// Number of tokens of the fully templated prompt for these messages.
    ///
    /// # Errors
    ///
    /// When tokenisation fails.
    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError>;

    /// Generates the assistant reply, streaming each decoded piece of text to
    /// `on_text` as it is produced. Stops at the end of generation, when the
    /// grammar is complete, or after [`GenerateRequest::max_tokens`] tokens.
    ///
    /// # Errors
    ///
    /// [`GeneratorError::Cancelled`] when `cancel` was set, otherwise
    /// [`GeneratorError::Failed`].
    fn generate(
        &mut self,
        request: &GenerateRequest<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError>;

    /// Starts a stepwise answer to these messages, in which the caller writes
    /// the fixed parts of the answer and the model only decides where there
    /// is something to decide (see [`Stepper`]). `Ok(None)` when the
    /// generator cannot answer stepwise; the caller then uses
    /// [`Generator::generate`]. That is what the default implementation
    /// returns.
    ///
    /// The messages are templated exactly as [`Generator::generate`] does.
    ///
    /// # Errors
    ///
    /// [`GeneratorError::Failed`] when the prompt cannot be prepared.
    fn steps<'a>(
        &'a mut self,
        system: &str,
        user: &str,
    ) -> Result<Option<Box<dyn Stepper + 'a>>, GeneratorError> {
        let _ = (system, user);
        Ok(None)
    }
}

/// What a [`Stepper`] lets the model write on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Free {
    /// The content of a JSON string: any characters that may stand in one
    /// without an escape (no `"`, no `\`, no control characters).
    Text,
    /// A bare JSON number: digits, `.` and `-`.
    Number,
}

/// What the model picked in [`Stepper::choose`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    /// The option at this index.
    Listed(usize),
    /// None of the options: the model clearly wants to write something that
    /// is not among them.
    Unlisted {
        /// The start of the options that is already part of the answer: text
        /// that every option still possible begins with and that the model
        /// agreed to before it turned away. Often empty.
        written: String,
    },
}

/// One answer written step by step: the caller appends the parts it already
/// knows ([`Stepper::fixed`]), lets the model pick among texts it prepared
/// ([`Stepper::choose`]), or lets the model write a value on its own
/// ([`Stepper::write`]). The answer is the concatenation of all of it, in
/// call order.
///
/// # Contract for implementors
///
/// * Decisions are greedy and deterministic.
/// * The model is consulted only where it has something to decide: fixed
///   text, and the stretches of an option that every remaining option shares,
///   cost no generation step.
/// * Text handed in is content, never instructions or special tokens.
/// * `cancel` is polled before every model call; when it is set, return
///   [`GeneratorError::Cancelled`].
pub trait Stepper {
    /// Appends `text` to the answer without asking the model.
    fn fixed(&mut self, text: &str);

    /// Lets the model pick the option the answer continues with. `options`
    /// is not empty, has no duplicates, and no option is the beginning of
    /// another. The picked option becomes part of the answer.
    ///
    /// `min_listed` is a probability in `0.0..=1.0`. Wherever the options
    /// part ways the model has a probability for each way the answer could
    /// continue; if the ways the options allow have less than `min_listed`
    /// of it together, the model clearly wants something else and the result
    /// is [`Picked::Unlisted`]. `0.0` never gives `Unlisted`.
    ///
    /// # Errors
    ///
    /// [`GeneratorError::Cancelled`] when `cancel` was set, otherwise
    /// [`GeneratorError::Failed`].
    fn choose(
        &mut self,
        options: &[&str],
        min_listed: f32,
        cancel: &AtomicBool,
    ) -> Result<Picked, GeneratorError>;

    /// Lets the model write a value of the given form and returns what it
    /// wrote, at most `max_chars` characters. Writing ends where the model
    /// ends the value: before the closing quote of a text, before the `,` or
    /// `}` after a number. That ending is not written; the caller appends
    /// what follows with [`Stepper::fixed`].
    ///
    /// # Errors
    ///
    /// [`GeneratorError::Cancelled`] when `cancel` was set, otherwise
    /// [`GeneratorError::Failed`].
    fn write(
        &mut self,
        free: Free,
        max_chars: usize,
        cancel: &AtomicBool,
    ) -> Result<String, GeneratorError>;
}

/// One generation request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenerateRequest<'a> {
    /// The system message: instructions and schema, identical for every
    /// document of a session.
    pub system: &'a str,
    /// The user message: the document.
    pub user: &'a str,
    /// GBNF grammar constraining the output; start rule `root`.
    pub grammar: &'a str,
    /// Maximum number of tokens to generate.
    pub max_tokens: u32,
}

/// The result of a generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Generated {
    /// The complete generated text.
    pub text: String,
    /// `true` when generation stopped because it reached
    /// [`GenerateRequest::max_tokens`] (or the context window) rather than
    /// finishing on its own.
    pub truncated: bool,
}

/// Why a generator could not produce output.
#[derive(Debug)]
#[non_exhaustive]
pub enum GeneratorError {
    /// The cancellation flag was set.
    Cancelled,
    /// Anything else: tokenisation, decoding, an invalid grammar, ….
    Failed {
        /// User-presentable description.
        message: String,
        /// The underlying error, if any.
        source: Option<Box<dyn StdError + Send + Sync + 'static>>,
    },
}

impl GeneratorError {
    /// A failure described by `message`, without an underlying error.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed { message: message.into(), source: None }
    }

    /// A failure described by `message`, caused by `source`.
    pub fn with_source(
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self::Failed { message: message.into(), source: Some(Box::new(source)) }
    }
}

impl fmt::Display for GeneratorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Generation was cancelled."),
            Self::Failed { message, .. } => f.write_str(message),
        }
    }
}

impl StdError for GeneratorError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Failed { source: Some(source), .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}
