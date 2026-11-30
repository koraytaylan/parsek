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
