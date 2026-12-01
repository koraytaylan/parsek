//! The loaded model, its reusable context and the generation loop.
//!
//! # Context reuse
//!
//! One llama context (KV cache + compute buffers) is allocated at load and
//! reused for every request. [`Model`] remembers which tokens the KV cache
//! holds (`cached`). A new prompt is compared with them; the longest common
//! prefix is kept and only the diverging suffix is removed from the cache
//! (`llama_memory_seq_rm`) and decoded. Extraction prompts start with the same
//! system prompt and schema, so typically only the document is processed.
//! The last prompt token is always re-decoded because its logits are needed.
//!
//! The bookkeeping is kept consistent on every path: `cached` grows only after
//! a successful decode, cancellation keeps what was decoded so far (a valid
//! prefix), and any decode failure clears both the cache and `cached`. If the
//! memory cannot drop a partial sequence (recurrent/hybrid models) or does not
//! hold exactly the expected positions, everything is cleared and the prompt
//! decoded from scratch.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::num::NonZeroU32;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::LlamaToken;
use llama_cpp_2::token::data::LlamaTokenData;
use llama_cpp_2::token::data_array::LlamaTokenDataArray;
use llama_cpp_2::vocab::LlamaVocab;
use llama_cpp_2::{DecodeError, LlamaBackendDeviceType};

use crate::added::AddedTokens;
use crate::ffi::{self, Engine};
use crate::logging::capture_errors;
use crate::options::{GpuPlan, ModelOptions, batch_sizes, effective_context};
use crate::steps::{self, TokenClasses};
use crate::template::{self, ChatFormat, Layout, Layouts, Part, SpecialTokens};
use crate::utf8::Utf8Assembler;
use crate::{Error, gbnf, threads};

/// Largest system or user text accepted (far beyond any context window; it
/// only keeps the tokenizer's 32-bit length arithmetic safe).
const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;
/// Largest grammar accepted.
const MAX_GRAMMAR_BYTES: usize = 64 * 1024;

/// Static facts about a loaded model and how it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ModelInfo {
    /// `general.name` from the GGUF metadata, if present.
    pub name: Option<String>,
    /// `general.architecture`, e.g. `"qwen3"`.
    pub architecture: String,
    /// Number of parameters.
    pub parameters: u64,
    /// Size of all tensors in bytes.
    pub size_bytes: u64,
    /// Quantization of the weights, e.g. `"Q4_K - Medium"`.
    pub quantization: String,
    /// Context window the model was trained with.
    pub trained_context_tokens: u32,
    /// Context window allocated for this session.
    pub context_tokens: u32,
    /// How chat prompts are produced.
    pub chat_format: ChatFormat,
    /// Compute backend running the offloaded layers: `"CPU"`, `"Metal"`,
    /// `"Vulkan"`, `"CUDA"`, …
    pub backend: String,
    /// Description of the GPU in use, if any.
    pub device: Option<String>,
    /// Layers (including the output layer) placed on the GPU.
    pub offloaded_layers: u32,
    /// Layers in the model, including the output layer.
    pub total_layers: u32,
    /// CPU threads used for token generation.
    pub threads: u32,
    /// CPU threads used for prompt processing.
    pub batch_threads: u32,
}

impl ModelInfo {
    /// Whether the GGUF file carries a chat template that is being used.
    pub fn has_chat_template(&self) -> bool {
        self.chat_format != ChatFormat::ChatMlFallback
    }
}

/// One chat completion request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Request<'a> {
    /// System instructions; empty for none. Leading/trailing whitespace is
    /// ignored.
    pub system: &'a str,
    /// User message (for extraction: instructions plus the document text).
    /// Leading/trailing whitespace is ignored.
    pub user: &'a str,
    /// GBNF grammar constraining the output; its start rule is `root`.
    pub grammar: Option<&'a str>,
    /// Maximum number of tokens to generate (further capped by the space left
    /// in the context window).
    pub max_tokens: u32,
    /// Sampling temperature; `0.0` selects greedy (deterministic) decoding.
    pub temperature: f32,
    /// Seed for sampling when `temperature > 0`.
    pub seed: u32,
}

/// Why generation stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// The model emitted an end-of-generation token (with a grammar: the
    /// output is complete).
    Stop,
    /// `max_tokens` or the end of the context window was reached.
    Length,
    /// The cancel flag was raised.
    Cancelled,
}

/// The result of [`Model::generate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Generated text (special tokens are not rendered).
    pub text: String,
    /// Tokens in the templated prompt.
    pub prompt_tokens: u32,
    /// Prompt tokens reused from the previous request's KV cache.
    pub cached_prompt_tokens: u32,
    /// Generated tokens (excluding the end-of-generation token).
    pub completion_tokens: u32,
    /// Why generation stopped.
    pub finish: Finish,
    /// Wall-clock time of the whole call.
    pub elapsed: Duration,
}

/// A loaded GGUF model with a reusable inference context.
///
/// `Model` is `Send` (it can be moved to a worker thread) but not `Sync`: all
/// methods that run the model take `&mut self`. Dropping it frees the model,
/// the context and all GPU buffers.
///
/// **Drop every `Model` before the process exits.** ggml's Metal backend
/// asserts during exit-time cleanup that all GPU buffers were released and
/// aborts the process otherwise (a crash report on an otherwise clean quit).
/// Do not keep a `Model` in a `static`, and join the worker thread that owns
/// it before returning from `main` or calling [`std::process::exit`].
pub struct Model {
    pub(crate) engine: Engine,
    layouts: Layouts,
    pub(crate) info: ModelInfo,
    /// Tokens whose keys/values are in the cache, at positions `0..len`.
    pub(crate) cached: Vec<LlamaToken>,
    pub(crate) batch: LlamaBatch<'static>,
    pub(crate) batch_capacity: usize,
    /// Reused buffer for full-vocabulary sampling.
    candidates: Vec<LlamaTokenData>,
    /// Added-token texts that message content must not produce.
    pub(crate) added: AddedTokens,
    /// Stepwise decoding: per token, whether free text may contain it; built on first use.
    token_classes: Option<Arc<TokenClasses>>,
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("info", &self.info)
            .field("cached_tokens", &self.cached.len())
            .finish_non_exhaustive()
    }
}

impl Model {
    /// Loads a GGUF model and allocates its inference context.
    ///
    /// Weights are memory-mapped (not locked) so the OS can share and page
    /// them; with [`crate::Gpu::Auto`] all layers go to the GPU when one is
    /// available. Flash attention is left on llama.cpp's `auto` policy (used
    /// when the backend supports it for the model), the KV cache lives with
    /// the layers, and sliding-window models keep a full-size cache so that
    /// prefix reuse works for them too.
    ///
    /// # Errors
    ///
    /// * [`Error::ModelNotFound`] / [`Error::Io`] if the file is missing or
    ///   unreadable;
    /// * [`Error::InvalidModel`] if it is not a GGUF file, is corrupt or
    ///   truncated, or uses an architecture this llama.cpp does not support;
    /// * [`Error::OutOfMemory`] if the weights or the context do not fit;
    /// * [`Error::Backend`] for other llama.cpp failures.
    pub fn load(options: &ModelOptions) -> Result<Self, Error> {
        let backend = crate::backend::get()?;
        let path = options.path.as_path();
        check_gguf_header(path)?;

        let gpu = options.gpu.plan();
        let mut params = LlamaModelParams::default()
            .with_use_mmap(true)
            .with_use_mlock(false)
            .with_n_gpu_layers(gpu.layers);
        if gpu.cpu_only {
            params = params.with_devices(&[]).map_err(|e| Error::Backend(e.to_string()))?;
        }
        let (loaded, errors) =
            capture_errors(|| LlamaModel::load_from_file(backend, path, &params));
        let llama_model = loaded.map_err(|error| match error {
            llama_cpp_2::LlamaModelLoadError::PathToStrError(_)
            | llama_cpp_2::LlamaModelLoadError::NullError(_) => invalid_model(
                path,
                "its path contains characters llama.cpp cannot open (non-UTF-8 or NUL)",
            ),
            llama_cpp_2::LlamaModelLoadError::NullResult => classify_load_failure(path, &errors),
        })?;

        let trained = llama_model.n_ctx_train();
        let context_tokens = effective_context(options.context_tokens, trained);
        let (batch_tokens, ubatch_tokens) = batch_sizes(context_tokens);
        let threads = threads::resolve(options.threads);
        let context_params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(context_tokens))
            .with_n_batch(batch_tokens)
            .with_n_ubatch(ubatch_tokens)
            .with_n_seq_max(1)
            .with_n_threads(i32::try_from(threads.generation).unwrap_or(1))
            .with_n_threads_batch(i32::try_from(threads.batch).unwrap_or(1))
            .with_swa_full(true);
        let (engine, errors) = capture_errors(|| Engine::new(llama_model, backend, context_params));
        let mut engine = engine.map_err(|_| Error::OutOfMemory {
            reason: describe_native_errors(&errors)
                .unwrap_or_else(|| "the inference context could not be allocated".into()),
        })?;

        let (model, context) = engine.parts();
        let context_tokens = context.n_ctx();
        let layouts = build_layouts(model);
        let added = AddedTokens::from_vocab(&model.vocab());
        let info = describe(model, gpu, &layouts, context_tokens, threads);
        log::info!(
            "loaded {} ({}, {}) on {} with {}/{} layers offloaded, context {} tokens, template {:?}",
            info.name.as_deref().unwrap_or(&info.architecture),
            info.architecture,
            info.quantization,
            info.backend,
            info.offloaded_layers,
            info.total_layers,
            info.context_tokens,
            info.chat_format,
        );
        let batch_capacity = batch_tokens as usize;
        Ok(Self {
            engine,
            layouts,
            info,
            cached: Vec::new(),
            batch: LlamaBatch::new(batch_capacity, 1),
            batch_capacity,
            candidates: Vec::new(),
            added,
            token_classes: None,
        })
    }

    /// Stepwise decoding: the token classes of both kinds of free value,
    /// built the first time they are needed.
    pub(crate) fn token_classes(&mut self) -> Arc<TokenClasses> {
        let engine = &self.engine;
        let classes = self.token_classes.get_or_insert_with(|| {
            let vocab = engine.model().vocab();
            let count = usize::try_from(engine.model().n_vocab()).unwrap_or(0);
            Arc::new(steps::build_token_classes(&vocab, count))
        });
        Arc::clone(classes)
    }

    /// The context window in tokens (prompt + generated output).
    pub fn context_tokens(&self) -> u32 {
        self.info.context_tokens
    }

    /// Facts about the model and how it is running.
    pub fn description(&self) -> &ModelInfo {
        &self.info
    }

    /// Number of tokens `text` occupies when it appears as message content.
    ///
    /// `text` is tokenized exactly as [`Model::generate`] tokenizes message
    /// content: the text of any added token (control or user-defined, e.g.
    /// `<|im_end|>`, `<think>`) is split so that it becomes ordinary tokens.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidPrompt`] if `text` contains a NUL character or exceeds
    /// 64 MiB.
    pub fn count_tokens(&self, text: &str) -> Result<usize, Error> {
        check_text(text, "text")?;
        let mut tokens = Vec::new();
        tokenize_content(&self.engine.model().vocab(), &self.added, text, &mut tokens);
        Ok(tokens.len())
    }

    /// Number of tokens of the fully templated prompt for `system` + `user`,
    /// i.e. [`Response::prompt_tokens`] of a request with these texts.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidPrompt`] if a text contains a NUL character or exceeds
    /// 64 MiB.
    pub fn prompt_tokens(&self, system: &str, user: &str) -> Result<usize, Error> {
        Ok(self.tokenize_prompt(system, user)?.len())
    }

    /// Runs one chat completion.
    ///
    /// The prompt is the model's chat template applied to `system` + `user`
    /// with an open assistant turn and reasoning disabled. Text is streamed to
    /// `on_text` in valid UTF-8 increments as it is generated; the full text
    /// is also returned. `cancel` is polled between prompt batches and before
    /// every token; cancellation returns [`Finish::Cancelled`] with the text
    /// produced so far and leaves the model ready for the next request.
    ///
    /// Sampling: the grammar (if any) masks invalid tokens, then greedy
    /// selection when `temperature == 0` (identical requests produce identical
    /// output), else temperature scaling and a distribution sampler seeded
    /// with `seed`. Generation stops at any end-of-generation token.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidPrompt`] for NUL characters, oversized texts or a
    ///   negative/non-finite temperature;
    /// * [`Error::InvalidGrammar`] if the grammar does not parse;
    /// * [`Error::ContextOverflow`] if the prompt leaves no room for output —
    ///   prompts are never truncated;
    /// * [`Error::OutOfMemory`] / [`Error::Backend`] if llama.cpp fails.
    pub fn generate(
        &mut self,
        request: &Request<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Response, Error> {
        let started = Instant::now();
        if !(request.temperature.is_finite() && request.temperature >= 0.0) {
            return Err(Error::InvalidPrompt(
                "the temperature must be a finite, non-negative number".into(),
            ));
        }
        let prompt = self.tokenize_prompt(request.system, request.user)?;
        let context_tokens = self.info.context_tokens;
        let room = (context_tokens as usize).saturating_sub(prompt.len());
        if room == 0 {
            return Err(Error::ContextOverflow { prompt_tokens: prompt.len(), context_tokens });
        }
        let mut sampling = Sampling::new(self.engine.model(), request)?;

        let Self { engine, cached, batch, batch_capacity, candidates, .. } = self;
        let (model, context) = engine.parts();
        let reused = reuse_cached_prefix(context, cached, &prompt);
        let mut response = Response {
            text: String::new(),
            prompt_tokens: count_u32(prompt.len()),
            cached_prompt_tokens: count_u32(reused),
            completion_tokens: 0,
            finish: Finish::Length,
            elapsed: Duration::ZERO,
        };

        let to_decode = &prompt[reused..];
        let chunks = to_decode.len().div_ceil(*batch_capacity);
        for (index, chunk) in to_decode.chunks(*batch_capacity).enumerate() {
            if cancel.load(Ordering::Relaxed) {
                response.finish = Finish::Cancelled;
                response.elapsed = started.elapsed();
                return Ok(response);
            }
            batch.clear();
            let last_chunk = index + 1 == chunks;
            for (offset, &token) in chunk.iter().enumerate() {
                let wants_logits = last_chunk && offset + 1 == chunk.len();
                add_to_batch(batch, token, cached.len() + offset, wants_logits)?;
            }
            decode(context, batch, cached)?;
            cached.extend_from_slice(chunk);
        }

        let vocab = model.vocab();
        let max_new = (request.max_tokens as usize).min(room);
        let mut logits_index = batch.n_tokens() - 1;
        let mut assembler = Utf8Assembler::default();
        let mut piece = Vec::with_capacity(32);
        response.finish = loop {
            if response.completion_tokens as usize >= max_new {
                break Finish::Length;
            }
            if cancel.load(Ordering::Relaxed) {
                break Finish::Cancelled;
            }
            let token = sampling.sample(context, logits_index, candidates)?;
            if vocab.is_eog(token) {
                break Finish::Stop;
            }
            sampling.accept(token)?;
            response.completion_tokens += 1;

            piece.clear();
            vocab.token_to_piece_into(token, &mut piece, false, None);
            let start = response.text.len();
            assembler.push(&piece, &mut response.text);
            if response.text.len() > start {
                on_text(&response.text[start..]);
            }

            if response.completion_tokens as usize >= max_new {
                break Finish::Length;
            }
            batch.clear();
            add_to_batch(batch, token, cached.len(), true)?;
            decode(context, batch, cached)?;
            cached.push(token);
            logits_index = 0;
        };
        let discarded = assembler.finish();
        if discarded > 0 {
            log::debug!("generation ended inside a UTF-8 sequence; dropped {discarded} bytes");
        }
        response.elapsed = started.elapsed();
        Ok(response)
    }

    /// Tokenizes the templated prompt.
    ///
    /// Template text is tokenized with special-token parsing (so `<|im_start|>`
    /// becomes one control token); message content never yields an added
    /// token. When no added token's text occurs in the filled prompt except
    /// entirely inside template text — the normal case — the whole prompt is
    /// tokenized in one piece, exactly as llama.cpp would. Otherwise (a
    /// document quoting `<|im_end|>` or `<think>`, or such text straddling a
    /// content boundary) template parts and content are tokenized separately
    /// and the content is split inside every occurrence (see the `added`
    /// module). A BOS token is prepended when the vocabulary wants one and the
    /// template did not already emit it.
    pub(crate) fn tokenize_prompt(
        &self,
        system: &str,
        user: &str,
    ) -> Result<Vec<LlamaToken>, Error> {
        check_text(system, "system prompt")?;
        check_text(user, "user message")?;
        let system = system.trim();
        let user = user.trim();
        let layout =
            if system.is_empty() { &self.layouts.user_only } else { &self.layouts.with_system };
        let vocab = self.engine.model().vocab();

        let (whole, content) = fill_layout(layout, system, user);
        let content_is_plain = self.added.occurrences(&whole).iter().all(|occurrence| {
            content
                .iter()
                .all(|range| occurrence.end <= range.start || occurrence.start >= range.end)
        });
        let mut tokens = if content_is_plain {
            vocab.tokenize(whole.as_bytes(), false, true)
        } else {
            let mut tokens = Vec::new();
            for part in layout.parts() {
                match part {
                    Part::Template(text) => {
                        vocab.tokenize_into(text.as_bytes(), &mut tokens, false, true);
                    }
                    Part::System => tokenize_content(&vocab, &self.added, system, &mut tokens),
                    Part::User => tokenize_content(&vocab, &self.added, user, &mut tokens),
                }
            }
            tokens
        };
        if vocab.should_add_bos() {
            let bos = vocab.bos();
            if is_valid_token(&vocab, bos) && tokens.first() != Some(&bos) {
                tokens.insert(0, bos);
            }
        }
        Ok(tokens)
    }
}

/// Sampler state for one request.
struct Sampling {
    grammar: Option<LlamaSampler>,
    /// `None` = greedy.
    distribution: Option<LlamaSampler>,
}

impl Sampling {
    fn new(model: &LlamaModel, request: &Request<'_>) -> Result<Self, Error> {
        let grammar = request.grammar.map(|grammar| compile_grammar(model, grammar)).transpose()?;
        let distribution = (request.temperature > 0.0).then(|| {
            LlamaSampler::chain_simple([
                LlamaSampler::temp(request.temperature),
                LlamaSampler::dist(request.seed),
            ])
        });
        Ok(Self { grammar, distribution })
    }

    /// Picks the next token from the logits of batch row `index`.
    ///
    /// Greedy decoding with a grammar first checks whether the unconstrained
    /// arg-max is allowed — true for almost every token of a schema-guided
    /// extraction — and only then masks the whole vocabulary. This is exact
    /// (the arg-max of the masked logits is the same token) and avoids
    /// matching ~150k token strings against the grammar at every step.
    fn sample(
        &mut self,
        context: &LlamaContext<'_>,
        index: i32,
        candidates: &mut Vec<LlamaTokenData>,
    ) -> Result<LlamaToken, Error> {
        let logits = context.get_logits_ith(index);
        if self.distribution.is_none() {
            let best = argmax(logits)
                .ok_or_else(|| Error::Backend("the model produced no logits".into()))?;
            let token = token_at(best);
            let allowed = self
                .grammar
                .as_mut()
                .is_none_or(|grammar| grammar_allows(grammar, token, logits[best]));
            if allowed {
                return Ok(token);
            }
        }

        candidates.clear();
        candidates.extend(
            logits
                .iter()
                .enumerate()
                .map(|(i, &logit)| LlamaTokenData::new(token_at(i), logit, 0.0)),
        );
        let mut array = LlamaTokenDataArray::new(std::mem::take(candidates), false);
        let selected = self.select(&mut array);
        *candidates = array.data;
        selected
    }

    fn select(&mut self, array: &mut LlamaTokenDataArray) -> Result<LlamaToken, Error> {
        if let Some(grammar) = self.grammar.as_mut() {
            array.apply_sampler(grammar);
            if !array.data.iter().any(|candidate| candidate.logit().is_finite()) {
                return Err(Error::Backend(
                    "the grammar admits no token of this model's vocabulary at this point".into(),
                ));
            }
        }
        match self.distribution.as_mut() {
            Some(distribution) => array.apply_sampler(distribution),
            None => array.apply_sampler(&mut LlamaSampler::greedy()),
        }
        let token = array
            .selected_token()
            .ok_or_else(|| Error::Backend("the sampler selected no token".into()))?;
        Ok(token)
    }

    /// Advances the grammar (and sampler state) past `token`.
    fn accept(&mut self, token: LlamaToken) -> Result<(), Error> {
        if let Some(grammar) = self.grammar.as_mut() {
            grammar.try_accept(token).map_err(|e| {
                Error::Backend(format!("the grammar rejected a sampled token ({e})"))
            })?;
        }
        if let Some(distribution) = self.distribution.as_mut() {
            distribution.accept(token);
        }
        Ok(())
    }
}

/// Whether the grammar leaves `token` selectable.
fn grammar_allows(grammar: &mut LlamaSampler, token: LlamaToken, logit: f32) -> bool {
    let mut single = LlamaTokenDataArray::new(vec![LlamaTokenData::new(token, logit, 0.0)], false);
    single.apply_sampler(grammar);
    single.data.first().is_some_and(|candidate| candidate.logit().is_finite())
}

/// Index of the first maximal finite logit (llama.cpp's greedy semantics).
pub(crate) fn argmax(logits: &[f32]) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (index, &logit) in logits.iter().enumerate() {
        if logit.is_nan() {
            continue;
        }
        if best.is_none_or(|(_, value)| logit > value) {
            best = Some((index, logit));
        }
    }
    best.map(|(index, _)| index)
}

/// Converts a vocabulary index to a token id (vocabularies are < 2³¹).
pub(crate) fn token_at(index: usize) -> LlamaToken {
    LlamaToken::new(i32::try_from(index).unwrap_or(i32::MAX))
}

fn compile_grammar(model: &LlamaModel, grammar: &str) -> Result<LlamaSampler, Error> {
    if grammar.contains('\0') {
        return Err(Error::InvalidGrammar("it contains a NUL character".into()));
    }
    if grammar.len() > MAX_GRAMMAR_BYTES {
        return Err(Error::InvalidGrammar("it is larger than 64 KiB".into()));
    }
    let vocab = model.vocab();
    let is_single_token =
        |literal: &str| vocab.tokenize(literal.as_bytes(), false, true).len() == 1;
    gbnf::validate(grammar, &is_single_token).map_err(Error::InvalidGrammar)?;
    let (sampler, errors) = capture_errors(|| LlamaSampler::grammar(model, grammar, "root"));
    sampler.map_err(|_| {
        Error::InvalidGrammar(
            describe_native_errors(&errors).unwrap_or_else(|| "llama.cpp rejected it".into()),
        )
    })
}

/// The longest prefix of `prompt` already in the cache that can be kept.
///
/// At least the last prompt token is always decoded again (its logits start
/// generation).
fn reusable_prefix(cached: &[LlamaToken], prompt: &[LlamaToken]) -> usize {
    let common = cached.iter().zip(prompt).take_while(|(a, b)| a == b).count();
    common.min(prompt.len().saturating_sub(1))
}

/// Trims the KV cache to the reusable prefix of `prompt` and returns its length.
pub(crate) fn reuse_cached_prefix(
    context: &mut LlamaContext<'_>,
    cached: &mut Vec<LlamaToken>,
    prompt: &[LlamaToken],
) -> usize {
    let mut keep = reusable_prefix(cached, prompt);
    if keep < cached.len() {
        let removed = keep > 0
            && u32::try_from(keep)
                .ok()
                .and_then(|p0| context.clear_kv_cache_seq(Some(0), Some(p0), None).ok())
                .unwrap_or(false);
        if !removed {
            keep = 0;
        }
    }
    // The memory must hold exactly positions 0..keep for sequence 0.
    let expected_max = i32::try_from(keep).map_or(i32::MAX, |k| k - 1);
    let consistent = keep == 0
        || (context.kv_cache_seq_pos_min(0) == 0
            && context.kv_cache_seq_pos_max(0) == expected_max);
    if keep == 0 || !consistent {
        context.clear_kv_cache();
        keep = 0;
    }
    cached.truncate(keep);
    keep
}

pub(crate) fn add_to_batch(
    batch: &mut LlamaBatch<'_>,
    token: LlamaToken,
    position: usize,
    logits: bool,
) -> Result<(), Error> {
    let position = i32::try_from(position)
        .map_err(|_| Error::Backend("token position exceeds the supported range".into()))?;
    batch.add(token, position, &[0], logits).map_err(|e| Error::Backend(e.to_string()))
}

/// Decodes `batch`; on failure the cache and its bookkeeping are cleared.
pub(crate) fn decode(
    context: &mut LlamaContext<'_>,
    batch: &mut LlamaBatch<'_>,
    cached: &mut Vec<LlamaToken>,
) -> Result<(), Error> {
    let (result, errors) = capture_errors(|| context.decode(batch));
    let Err(error) = result else {
        return Ok(());
    };
    context.clear_kv_cache();
    cached.clear();
    let details = describe_native_errors(&errors);
    Err(match error {
        DecodeError::Unknown(-2) => Error::OutOfMemory {
            reason: details.unwrap_or_else(|| "a compute buffer could not be allocated".into()),
        },
        other => Error::Backend(details.unwrap_or_else(|| other.to_string())),
    })
}

pub(crate) fn count_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn check_text(text: &str, what: &str) -> Result<(), Error> {
    if text.contains('\0') {
        return Err(Error::InvalidPrompt(format!("the {what} contains a NUL character")));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(Error::InvalidPrompt(format!("the {what} is larger than 64 MiB")));
    }
    Ok(())
}

/// Tokenizes message content so that it can only produce ordinary tokens.
pub(crate) fn tokenize_content(
    vocab: &LlamaVocab<'_>,
    added: &AddedTokens,
    text: &str,
    tokens: &mut Vec<LlamaToken>,
) {
    for piece in added.split(text) {
        vocab.tokenize_into(piece.as_bytes(), tokens, false, false);
    }
}

/// The prompt text for `layout`, and the byte ranges of the inserted content.
fn fill_layout(layout: &Layout, system: &str, user: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::new();
    let mut content = Vec::with_capacity(2);
    for part in layout.parts() {
        let (text, is_content) = match part {
            Part::Template(text) => (text.as_str(), false),
            Part::System => (system, true),
            Part::User => (user, true),
        };
        let start = out.len();
        out.push_str(text);
        if is_content {
            content.push(start..out.len());
        }
    }
    (out, content)
}

fn is_valid_token(vocab: &LlamaVocab<'_>, token: LlamaToken) -> bool {
    (0..vocab.n_tokens()).contains(&token.0)
}

/// Text of a special token, or an empty string if the model has none.
fn special_token_text(vocab: &LlamaVocab<'_>, token: LlamaToken) -> String {
    if !is_valid_token(vocab, token) {
        return String::new();
    }
    String::from_utf8_lossy(&vocab.token_to_piece(token, true, None)).into_owned()
}

fn build_layouts(model: &LlamaModel) -> Layouts {
    let vocab = model.vocab();
    let special = SpecialTokens {
        bos: special_token_text(&vocab, vocab.bos()),
        eos: special_token_text(&vocab, vocab.eos()),
    };
    let embedded = model.chat_template(None).ok();
    let source = embedded.as_ref().and_then(|t| t.to_str().ok());
    let legacy = |messages: &[(&str, &str)]| -> Result<String, String> {
        let template = embedded.as_ref().ok_or("the model has no chat template")?;
        let chat = messages
            .iter()
            .map(|&(role, content)| LlamaChatMessage::new(role.to_owned(), content.to_owned()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        model.apply_chat_template(template, &chat, true).map_err(|e| e.to_string())
    };
    template::build_layouts(source, &special, &legacy)
}

fn describe(
    model: &LlamaModel,
    gpu: GpuPlan,
    layouts: &Layouts,
    context_tokens: u32,
    threads: threads::Threads,
) -> ModelInfo {
    let meta = |key: &str| model.meta_val_str(key).ok().filter(|v| !v.is_empty());
    let total_layers = model.n_layer().saturating_add(1);
    let device = if gpu.cpu_only {
        None
    } else {
        llama_cpp_2::list_llama_ggml_backend_devices().into_iter().find(|device| {
            matches!(
                device.device_type,
                LlamaBackendDeviceType::Gpu | LlamaBackendDeviceType::IntegratedGpu
            )
        })
    };
    let (backend, device, offloaded_layers) = match device {
        Some(device) => {
            let description =
                if device.description.is_empty() { device.name } else { device.description };
            (backend_name(device.backend), Some(description), gpu.layers.min(total_layers))
        }
        None => (String::from("CPU"), None, 0),
    };
    ModelInfo {
        name: meta("general.name"),
        architecture: meta("general.architecture").unwrap_or_else(|| "unknown".into()),
        parameters: model.n_params(),
        size_bytes: model.size(),
        quantization: meta("general.file_type")
            .and_then(|v| v.parse::<u32>().ok())
            .map_or_else(|| "unknown".into(), ffi::ftype_name),
        trained_context_tokens: model.n_ctx_train(),
        context_tokens,
        chat_format: layouts.format,
        backend,
        device,
        offloaded_layers,
        total_layers,
        threads: threads.generation,
        batch_threads: threads.batch,
    }
}

/// Display name of a ggml backend registry name (`"MTL"` is ggml's Metal).
fn backend_name(registry_name: String) -> String {
    if registry_name == "MTL" { String::from("Metal") } else { registry_name }
}

fn invalid_model(path: &Path, reason: impl Into<String>) -> Error {
    Error::InvalidModel { path: path.to_path_buf(), reason: reason.into() }
}

/// Rejects missing, unreadable and non-GGUF files before llama.cpp sees them.
fn check_gguf_header(path: &Path) -> Result<(), Error> {
    let io_error = |source: std::io::Error| {
        if source.kind() == std::io::ErrorKind::NotFound {
            Error::ModelNotFound(path.to_path_buf())
        } else {
            Error::Io { path: path.to_path_buf(), source }
        }
    };
    let metadata = std::fs::metadata(path).map_err(io_error)?;
    if !metadata.is_file() {
        return Err(invalid_model(path, "it is not a regular file"));
    }
    let mut magic = [0_u8; 4];
    match File::open(path).and_then(|mut file| file.read_exact(&mut magic)) {
        Ok(()) if &magic == b"GGUF" => Ok(()),
        Ok(()) => Err(invalid_model(path, "it is not a GGUF file")),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(invalid_model(path, "it is too small to be a GGUF file"))
        }
        Err(e) => Err(io_error(e)),
    }
}

/// Maps llama.cpp's logged errors after a failed load to an [`Error`].
fn classify_load_failure(path: &Path, errors: &[String]) -> Error {
    let details = describe_native_errors(errors);
    let lower = details.as_deref().unwrap_or_default().to_ascii_lowercase();
    if lower.contains("unknown model architecture") {
        invalid_model(
            path,
            format!("its architecture is not supported ({})", details.unwrap_or_default()),
        )
    } else if ["out of memory", "failed to allocate", "unable to allocate", "cannot allocate"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        Error::OutOfMemory { reason: details.unwrap_or_default() }
    } else {
        invalid_model(
            path,
            details.unwrap_or_else(|| "llama.cpp could not load it (corrupt or truncated?)".into()),
        )
    }
}

/// Joins captured llama.cpp error lines into one sentence fragment, without
/// the `function_name: ` prefixes llama.cpp puts in front of its messages.
fn describe_native_errors(errors: &[String]) -> Option<String> {
    let messages: Vec<&str> = errors
        .iter()
        .map(|line| strip_function_prefixes(line))
        .filter(|line| !line.is_empty())
        .collect();
    (!messages.is_empty()).then(|| messages.join("; "))
}

fn strip_function_prefixes(mut line: &str) -> &str {
    while let Some((head, rest)) = line.split_once(": ")
        && !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        line = rest;
    }
    line.trim()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    fn tokens(ids: &[i32]) -> Vec<LlamaToken> {
        ids.iter().copied().map(LlamaToken::new).collect()
    }

    #[test]
    fn reusable_prefix_keeps_common_tokens_but_not_the_last_prompt_token() {
        let cached = tokens(&[1, 2, 3, 4, 5]);
        assert_eq!(reusable_prefix(&cached, &tokens(&[1, 2, 3, 9, 9])), 3);
        assert_eq!(reusable_prefix(&cached, &tokens(&[1, 2, 3, 4, 5])), 4);
        assert_eq!(reusable_prefix(&cached, &tokens(&[1, 2, 3])), 2);
        assert_eq!(reusable_prefix(&cached, &tokens(&[1, 2, 3, 4, 5, 6, 7])), 5);
        assert_eq!(reusable_prefix(&cached, &tokens(&[7])), 0);
        assert_eq!(reusable_prefix(&[], &tokens(&[1, 2])), 0);
        assert_eq!(reusable_prefix(&cached, &[]), 0);
    }

    #[test]
    fn argmax_picks_first_maximum_and_ignores_nan() {
        assert_eq!(argmax(&[0.5, 2.0, 2.0, -1.0]), Some(1));
        assert_eq!(argmax(&[f32::NAN, -3.0, f32::NAN]), Some(1));
        assert_eq!(argmax(&[f32::NEG_INFINITY, f32::NEG_INFINITY]), Some(0));
        assert_eq!(argmax(&[]), None);
        assert_eq!(argmax(&[f32::NAN]), None);
    }

    #[test]
    fn text_validation() {
        assert!(check_text("ok", "text").is_ok());
        let error = check_text("a\0b", "user message").unwrap_err();
        assert_eq!(
            error.to_string(),
            "The prompt is invalid: the user message contains a NUL character."
        );
    }

    #[test]
    fn native_error_prefixes_are_stripped() {
        assert_eq!(
            strip_function_prefixes(
                "llama_model_load: error loading model: unknown model architecture: 'foo'"
            ),
            "error loading model: unknown model architecture: 'foo'"
        );
        assert_eq!(strip_function_prefixes("plain message"), "plain message");
        assert_eq!(describe_native_errors(&[]), None);
        assert_eq!(describe_native_errors(&["f: a".into(), "g_h: b".into()]), Some("a; b".into()));
    }

    #[test]
    fn load_failures_are_classified() {
        let path = Path::new("m.gguf");
        let arch = classify_load_failure(
            path,
            &["llama_model_load: error loading model: unknown model architecture: 'x'".into()],
        );
        assert!(
            matches!(&arch, Error::InvalidModel { reason, .. } if reason.starts_with("its architecture is not supported"))
        );
        let oom = classify_load_failure(
            path,
            &["ggml_backend_metal_buffer_type_alloc_buffer: error: failed to allocate buffer"
                .into()],
        );
        assert!(matches!(oom, Error::OutOfMemory { .. }));
        let other = classify_load_failure(path, &[]);
        assert!(matches!(other, Error::InvalidModel { .. }));
    }

    /// Loads `PARSEK_TEST_MODEL` on the CPU, or skips.
    #[allow(clippy::print_stderr, reason = "skip message")]
    fn test_model() -> Option<Model> {
        let Some(path) = std::env::var_os("PARSEK_TEST_MODEL") else {
            eprintln!("skipped: set PARSEK_TEST_MODEL=/path/to/model.gguf to run this test");
            return None;
        };
        let mut options = ModelOptions::new(std::path::PathBuf::from(path));
        options.gpu = crate::Gpu::Disabled;
        options.context_tokens = 1024;
        Some(Model::load(&options).unwrap())
    }

    /// The validator and llama.cpp's parser must agree at the edges of
    /// llama.cpp's limits (llama.cpp prints rejected grammars to stderr, which
    /// is expected output of this test).
    #[test]
    fn grammar_validator_agrees_with_llama_cpp() {
        let Some(model) = test_model() else { return };
        let llama = model.engine.model();
        let vocab = llama.vocab();
        let single = |literal: &str| vocab.tokenize(literal.as_bytes(), false, true).len() == 1;
        let cases = [
            "root ::= (\"a\"{0,19}){0,100}",
            "root ::= (\"a\"{0,20}){0,100}",
            "root ::= \"a\"{0,20}{0,100}",
            "root ::= \"a\"{0,20}{0,101}",
            "root ::= \"a\"{0,2000}",
            "root ::= \"a\"{0,2001}",
            "root ::= \"a\"{2000}",
            "root ::= \"a\"{2001}",
            "root ::= \"a\"{5,3000}",
            "root ::= (\"a\" | \"b\"{0,9})+",
            "root ::= (x y){0,500}\nx ::= \"x\"\ny ::= \"y\"",
            "root ::= (x y){0,1000}\nx ::= \"x\"\ny ::= \"y\"",
            "root ::= <|im_end|>",
            "root ::= [a-",
        ];
        for grammar in cases {
            let ours = gbnf::validate(grammar, &single).is_ok();
            let theirs = LlamaSampler::grammar(llama, grammar, "root").is_ok();
            assert_eq!(ours, theirs, "{grammar}");
        }
    }

    #[test]
    fn content_never_produces_added_tokens() {
        let Some(model) = test_model() else { return };
        let vocab = model.engine.model().vocab();
        let is_added = |token: &LlamaToken| {
            let attrs = vocab.attr(*token);
            attrs.contains(llama_cpp_2::token_type::LlamaTokenAttr::Control)
                || attrs.contains(llama_cpp_2::token_type::LlamaTokenAttr::UserDefined)
        };
        let base = model.tokenize_prompt("S", "x").unwrap().iter().filter(|t| is_added(t)).count();
        for text in
            ["<think>", "</think>", "<tool_call>", "<|im_start|>", "<|im_end|>", "<|endoftext|>"]
        {
            assert!(model.count_tokens(text).unwrap() > 1, "{text}");
            let injected = format!("before {text} after");
            let prompt = model.tokenize_prompt(&injected, &injected).unwrap();
            assert_eq!(prompt.iter().filter(|t| is_added(t)).count(), base, "{text}");
            // Straddling the end of the content: "<|im_" + "end|>"-free template.
            let tail = &text[..text.len() - 1];
            let prompt = model.tokenize_prompt("S", tail).unwrap();
            assert_eq!(prompt.iter().filter(|t| is_added(t)).count(), base, "{tail}");
        }
        // Plain text is tokenized in one piece, exactly as llama.cpp would.
        let user = "Invoice 2024-117 from ACME Tools GmbH, total 49.00 EUR <b>bold</b> | x";
        let (whole, _) = fill_layout(&model.layouts.with_system, "System text.", user);
        assert_eq!(
            model.tokenize_prompt("System text.", user).unwrap(),
            vocab.tokenize(whole.as_bytes(), false, true)
        );
        assert_eq!(
            model.count_tokens(user).unwrap(),
            vocab.tokenize(user.as_bytes(), false, false).len()
        );
    }

    #[test]
    fn header_check_distinguishes_missing_short_and_foreign_files() {
        let dir = std::env::temp_dir().join(format!("parsek-llm-header-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.gguf");
        assert!(matches!(check_gguf_header(&missing), Err(Error::ModelNotFound(_))));
        let short = dir.join("short.gguf");
        std::fs::write(&short, b"GG").unwrap();
        assert!(matches!(check_gguf_header(&short), Err(Error::InvalidModel { .. })));
        let foreign = dir.join("foreign.gguf");
        std::fs::write(&foreign, b"PK\x03\x04rest").unwrap();
        assert!(matches!(check_gguf_header(&foreign), Err(Error::InvalidModel { .. })));
        let good = dir.join("good.gguf");
        std::fs::write(&good, b"GGUF\x03\0\0\0").unwrap();
        assert!(check_gguf_header(&good).is_ok());
        assert!(matches!(check_gguf_header(&dir), Err(Error::InvalidModel { .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
