//! Local inference runtime for GGUF models, built on llama.cpp.
//!
//! `parsek-llm` loads a quantized model and runs **grammar-constrained,
//! deterministic chat completions** for document extraction, as fast as the
//! hardware allows: Metal on Apple Silicon, CPU elsewhere by default, Vulkan,
//! CUDA or `ROCm` through the opt-in cargo features `vulkan`, `cuda` and `rocm`.
//! The API is blocking; callers run it on a worker thread they own.
//!
//! # Design
//!
//! * **One model, one context.** [`Model::load`] memory-maps the weights,
//!   offloads layers to the GPU and allocates a single inference context
//!   (KV cache + compute buffers) that every request reuses. [`Model`] is
//!   `Send`, not `Sync`.
//! * **Prefix reuse.** Between requests the KV cache is kept; a new prompt only
//!   decodes from the first token where it differs from the previous one, so
//!   the shared system prompt and schema of an extraction batch are processed
//!   once ([`Response::cached_prompt_tokens`]).
//! * **Faithful chat templates.** The model's own Jinja chat template is
//!   rendered (with `enable_thinking = false` for reasoning models); templates
//!   without a system role get the system text folded into the user turn;
//!   models without a template fall back to `ChatML`. See [`ChatFormat`].
//! * **Untrusted content stays content.** The system and user text can never
//!   produce an added token of the vocabulary — neither a control token such
//!   as `<|im_end|>` nor a user-defined one such as `<think>`: occurrences of
//!   their text are split so they tokenize as ordinary tokens. (Added tokens
//!   that are a single character are exempt; they cannot be split.)
//! * **Constrained, deterministic output.** An optional GBNF grammar masks the
//!   vocabulary at each step; `temperature == 0` selects greedy decoding.
//!   Grammars (at most 64 KiB) are validated before llama.cpp sees them, so a
//!   bad grammar is an [`Error::InvalidGrammar`], never a crash, a runaway
//!   allocation or console noise. The validator mirrors every error condition
//!   of llama.cpp's grammar parser; only a discrepancy between the two (a bug)
//!   could still let llama.cpp reject a grammar, in which case llama.cpp
//!   prints its message and the grammar to stderr itself and the result is
//!   still an [`Error::InvalidGrammar`].
//! * **Quiet.** llama.cpp/ggml logging is routed into the `log` facade at
//!   `debug`/`trace` level under the target `llama.cpp`; nothing is written to
//!   stdout or stderr.
//! * **Stepwise answers.** [`Model::steps`] lets the caller write the parts of an
//!   answer it already knows; the model is asked only where the answer decides
//!   (which of a few texts comes next, or a free value), so most tokens need no
//!   model call of their own.
//! * **Threads.** Generation uses the performance cores, prompt processing all
//!   logical CPUs (heuristics documented on [`ModelOptions::threads`]).
//!
//! The backend is initialised once per process on the first load; dropping a
//! [`Model`] frees its memory and another model can be loaded afterwards.
//! Build and packaging notes (CPU instruction sets, GPU features, static
//! linking) are in `BUILD.md` next to this crate's manifest.
//!
//! # Example
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//! use parsek_llm::{Finish, Model, ModelOptions, Request};
//!
//! # fn main() -> Result<(), parsek_llm::Error> {
//! let mut model = Model::load(&ModelOptions::new("qwen3-1.7b-q4_k_m.gguf"))?;
//! let grammar = r#"root ::= "{\"total\": " [0-9]+ "}""#;
//! let request = Request {
//!     system: "Extract the invoice total as JSON.",
//!     user: "Invoice #42 … Total due: 1250 EUR",
//!     grammar: Some(grammar),
//!     max_tokens: 64,
//!     temperature: 0.0,
//!     seed: 0,
//! };
//! let cancel = AtomicBool::new(false);
//! let response = model.generate(&request, &cancel, &mut |piece| print!("{piece}"))?;
//! assert_eq!(response.finish, Finish::Stop);
//! # Ok(())
//! # }
//! ```

mod added;
mod backend;
mod error;
mod ffi;
mod gbnf;
mod logging;
mod model;
mod options;
mod steps;
mod template;
mod threads;
mod utf8;

pub use error::Error;
pub use model::{Finish, Model, ModelInfo, Request, Response};
pub use options::{DEFAULT_CONTEXT_TOKENS, Gpu, MIN_CONTEXT_TOKENS, ModelOptions};
pub use steps::{Choice, Free, Steps};
pub use template::ChatFormat;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    fn assert_send<T: Send>() {}

    #[test]
    fn model_is_send() {
        assert_send::<Model>();
    }
}
