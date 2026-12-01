//! The crate's error type.

use std::fmt;
use std::path::PathBuf;

/// Everything that can go wrong while loading a model or generating text.
///
/// Messages are complete sentences meant to be shown to the user verbatim.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The model file does not exist.
    ModelNotFound(PathBuf),
    /// The model file could not be read.
    Io {
        /// The model file.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The file is not a GGUF model llama.cpp can run: wrong format, corrupt,
    /// truncated or an unsupported architecture.
    InvalidModel {
        /// The model file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// The model, its context or a compute buffer does not fit in (GPU) memory.
    OutOfMemory {
        /// Details reported by llama.cpp.
        reason: String,
    },
    /// The templated prompt does not leave room for a single generated token.
    ContextOverflow {
        /// Tokens in the templated prompt.
        prompt_tokens: usize,
        /// Size of the model's context window.
        context_tokens: u32,
    },
    /// The GBNF grammar could not be parsed or has no `root` rule.
    InvalidGrammar(String),
    /// The request cannot be turned into a prompt (interior NUL byte,
    /// absurd size, invalid sampling parameters, …).
    InvalidPrompt(String),
    /// llama.cpp failed in an unexpected way.
    Backend(String),
    /// The cancellation flag was raised during a stepwise answer
    /// ([`crate::Steps`]).
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelNotFound(path) => {
                write!(f, "The model file {} does not exist.", path.display())
            }
            Self::Io { path, source } => {
                write!(f, "The model file {} could not be read: {source}.", path.display())
            }
            Self::InvalidModel { path, reason } => {
                write!(f, "The file {} is not a usable GGUF model: {reason}.", path.display())
            }
            Self::OutOfMemory { reason } => write!(
                f,
                "Not enough memory to run the model ({reason}). Try a smaller model, a smaller \
                 context window or fewer GPU layers."
            ),
            Self::ContextOverflow { prompt_tokens, context_tokens } => write!(
                f,
                "The prompt needs {prompt_tokens} tokens but the model's context window holds \
                 only {context_tokens}."
            ),
            Self::InvalidGrammar(reason) => write!(f, "The output grammar is invalid: {reason}."),
            Self::InvalidPrompt(reason) => write!(f, "The prompt is invalid: {reason}."),
            Self::Backend(reason) => write!(f, "The inference engine failed: {reason}."),
            Self::Cancelled => f.write_str("Generation was cancelled."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn messages_are_user_presentable() {
        let cases = [
            (
                Error::ModelNotFound(PathBuf::from("m.gguf")),
                "The model file m.gguf does not exist.",
            ),
            (
                Error::InvalidModel { path: "x.bin".into(), reason: "not a GGUF file".into() },
                "The file x.bin is not a usable GGUF model: not a GGUF file.",
            ),
            (
                Error::ContextOverflow { prompt_tokens: 9000, context_tokens: 8192 },
                "The prompt needs 9000 tokens but the model's context window holds only 8192.",
            ),
            (
                Error::InvalidGrammar("expecting name at x".into()),
                "The output grammar is invalid: expecting name at x.",
            ),
            (
                Error::InvalidPrompt("contains a NUL byte".into()),
                "The prompt is invalid: contains a NUL byte.",
            ),
            (Error::Backend("decode failed".into()), "The inference engine failed: decode failed."),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
        let oom = Error::OutOfMemory { reason: "Metal buffer".into() }.to_string();
        assert!(oom.starts_with("Not enough memory to run the model (Metal buffer)."));
    }

    #[test]
    fn io_errors_are_chained() {
        let error = Error::Io {
            path: "m.gguf".into(),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        };
        assert_eq!(error.to_string(), "The model file m.gguf could not be read: denied.");
        assert!(error.source().is_some());
        assert!(Error::Backend(String::new()).source().is_none());
    }
}
