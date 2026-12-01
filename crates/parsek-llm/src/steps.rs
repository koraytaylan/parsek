//! Stepwise answers: the caller writes the parts of an answer it already
//! knows, and the model is asked only where the answer really decides.
//!
//! A model call costs far more than a token decoded inside a call, so the
//! work is organised around two rules: tokens are decoded in as few calls as
//! possible, and no call is made for a token that is not a decision (the only
//! way forward, or text the caller wrote). Text the caller writes is kept as
//! text until the next decision and tokenized together with what follows, so
//! that the token boundaries are the ones the model knows from training.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::token::LlamaToken;
use llama_cpp_2::vocab::LlamaVocab;

use crate::added::AddedTokens;
use crate::model::{
    add_to_batch, argmax, count_u32, decode, reuse_cached_prefix, token_at, tokenize_content,
};
use crate::utf8::Utf8Assembler;
use crate::{Error, Model};

/// What [`Steps::write`] lets the model write on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Free {
    /// The content of a JSON string: any characters that may stand in one
    /// without an escape (no `"`, no `\`, no control characters).
    Text,
    /// A bare JSON number: digits, `.` and `-`.
    Number,
}

/// What the model picked in [`Steps::choose`].
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    /// One of the options.
    Listed {
        /// Its index.
        index: usize,
        /// The probability the model gave it among the options: the product,
        /// over every point where the options part ways, of the chosen way's
        /// share of the ways the options allow.
        probability: f32,
    },
    /// None of the options: the model clearly wants something else.
    Unlisted {
        /// The start of the options that is already part of the answer.
        written: String,
    },
}

/// One answer written step by step; see [`Model::steps`].
///
/// The text of the answer is what has been fixed, what the model picked and
/// what it wrote, in order. Decoded tokens are in the model's cache; decided
/// tokens that are not decoded yet are in `queue`; decided text that is not
/// tokenized yet is in `pending`.
///
/// An error other than [`Error::Cancelled`] leaves the answer unusable: drop
/// the `Steps` and start again. After a cancellation, [`Steps::write`] has
/// already decoded the text it wrote, which it did not return; drop the
/// `Steps` as well.
pub struct Steps<'m> {
    model: &'m mut Model,
    /// Decided tokens that are not decoded yet.
    queue: Vec<LlamaToken>,
    /// Decided text that is not tokenized yet.
    pending: Vec<u8>,
    /// Batch row holding the logits after the last decode; negative when an
    /// earlier error left none.
    logits_index: i32,
    prompt_tokens: u32,
    decode_calls: u32,
}

impl fmt::Debug for Steps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Steps")
            .field("prompt_tokens", &self.prompt_tokens)
            .field("decode_calls", &self.decode_calls)
            .field("queued_tokens", &self.queue.len())
            .field("pending_bytes", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl Model {
    /// Starts a stepwise answer to `system` + `user`, templated exactly as
    /// [`Model::generate`] does.
    ///
    /// Nothing is decoded yet: the prompt is decoded by the first call that
    /// needs the model's opinion. The model is borrowed until the returned
    /// [`Steps`] is dropped; afterwards it can run [`Model::generate`] again.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use std::sync::atomic::AtomicBool;
    /// use parsek_llm::{Choice, Free, Model, ModelOptions};
    ///
    /// # fn main() -> Result<(), parsek_llm::Error> {
    /// let mut model = Model::load(&ModelOptions::new("qwen3-1.7b-q4_k_m.gguf"))?;
    /// let cancel = AtomicBool::new(false);
    /// let mut steps = model.steps("Extract the invoice as JSON.", "Invoice #42 ... Total 1250 EUR")?;
    /// steps.fixed("{\"vendor\":\"");
    /// let vendor = steps.write(Free::Text, 64, &cancel)?;
    /// steps.fixed("\",\"total\":");
    /// let total = match steps.choose(&["1250.00}", "125.00}"], 0.05, &cancel)? {
    ///     Choice::Listed { index, .. } => index,
    ///     Choice::Unlisted { .. } => 0,
    /// };
    /// let _ = (vendor, total);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Model::generate`] for the prompt: [`Error::InvalidPrompt`] for a
    /// NUL character or a text over 64 MiB, and [`Error::ContextOverflow`] if
    /// the prompt leaves no room for output.
    pub fn steps(&mut self, system: &str, user: &str) -> Result<Steps<'_>, Error> {
        let prompt = self.tokenize_prompt(system, user)?;
        let context_tokens = self.info.context_tokens;
        if prompt.len() >= context_tokens as usize {
            return Err(Error::ContextOverflow { prompt_tokens: prompt.len(), context_tokens });
        }
        let reused = {
            let Model { engine, cached, .. } = &mut *self;
            let (_, context) = engine.parts();
            reuse_cached_prefix(context, cached, &prompt)
        };
        Ok(Steps {
            model: self,
            queue: prompt[reused..].to_vec(),
            pending: Vec::new(),
            logits_index: 0,
            prompt_tokens: count_u32(prompt.len()),
            decode_calls: 0,
        })
    }
}

impl Steps<'_> {
    /// Tokens in the templated prompt.
    pub fn prompt_tokens(&self) -> u32 {
        self.prompt_tokens
    }

    /// Model calls made so far for this answer: one for each decode of the
    /// queued tokens, which happens only at a decision or a free value.
    pub fn decode_calls(&self) -> u32 {
        self.decode_calls
    }

    /// Appends `text` to the answer without asking the model.
    ///
    /// The text is tokenized together with what follows it, so it does not
    /// cost a model call by itself.
    pub fn fixed(&mut self, text: &str) {
        self.pending.extend_from_slice(text.as_bytes());
    }

    /// Lets the model pick the option the answer continues with.
    ///
    /// The options are tokenized together with the text written before them.
    /// The model is asked only at the first token where the options differ,
    /// and again at each later point where the remaining options differ; at
    /// every other token the only option is taken without a call. With one
    /// option there is no call at all. The options are written to the answer
    /// as text, so after `Listed` the answer continues after the chosen
    /// option.
    ///
    /// `min_listed` is the least total share the options must have in the
    /// model's distribution at a decision. When the model gives less, it
    /// wants something that is not offered: the answer returns
    /// [`Choice::Unlisted`] with the part of the options that is already
    /// written (see that variant). `0.0` never answers `Unlisted`.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidPrompt`] if `options` is empty, or one option is the
    ///   beginning of another (or the same text);
    /// * [`Error::Cancelled`] when `cancel` was set; the answer is unchanged;
    /// * [`Error::ContextOverflow`] if the answer no longer fits the context
    ///   window;
    /// * [`Error::OutOfMemory`] / [`Error::Backend`] if llama.cpp fails.
    pub fn choose(
        &mut self,
        options: &[&str],
        min_listed: f32,
        cancel: &AtomicBool,
    ) -> Result<Choice, Error> {
        if options.is_empty() {
            return Err(Error::InvalidPrompt("there are no options to choose from".into()));
        }
        for (first, a) in options.iter().enumerate() {
            for (second, b) in options.iter().enumerate() {
                if first != second && b.starts_with(*a) {
                    return Err(Error::InvalidPrompt(format!(
                        "the option {a:?} is the beginning of {b:?} (or the same text)"
                    )));
                }
            }
        }

        // Queued tokens stay as they are: at the first decision they are the
        // prompt, whose control tokens have no text. Only the pending text
        // is tokenized with each option.
        let sequences: Vec<Vec<LlamaToken>> = {
            let vocab = self.model.engine.model().vocab();
            options
                .iter()
                .map(|option| {
                    let mut text = self.pending.clone();
                    text.extend_from_slice(option.as_bytes());
                    let mut tokens = Vec::new();
                    tokenize_bytes(&vocab, &self.model.added, &text, &mut tokens);
                    tokens
                })
                .collect()
        };
        let old = self.pending.len();
        let with_listed = min_listed > 0.0;
        let mut alive: Vec<usize> = (0..options.len()).collect();
        let mut position = 0;
        // Tokens of `sequences[alive[0]]` before `moved` are decoded.
        let mut moved = 0;
        let mut probability = 1.0_f32;

        while alive.len() > 1 {
            let mut next: Vec<LlamaToken> = Vec::new();
            for &option in &alive {
                let Some(&token) = sequences[option].get(position) else {
                    return Err(Error::InvalidPrompt(format!(
                        "the option {:?} is the beginning of another option",
                        options[option]
                    )));
                };
                if !next.contains(&token) {
                    next.push(token);
                }
            }
            let token = if let [only] = next.as_slice() {
                *only
            } else {
                self.queue.extend_from_slice(&sequences[alive[0]][moved..position]);
                moved = position;
                if let Err(error) = self.flush(cancel) {
                    self.queue.clear();
                    return Err(error);
                }
                let weighing = {
                    let (_, context) = self.model.engine.parts();
                    let logits = current_logits(context, self.logits_index)?;
                    weigh(logits, &next, with_listed)
                        .ok_or_else(|| Error::Backend("the model gave no usable scores".into()))?
                };
                if weighing.listed < min_listed {
                    let option = options[alive[0]];
                    let mut decoded = Vec::new();
                    {
                        let vocab = self.model.engine.model().vocab();
                        for &token in &sequences[alive[0]][..position] {
                            vocab.token_to_piece_into(token, &mut decoded, false, None);
                        }
                    }
                    let mut full = self.pending.clone();
                    full.extend_from_slice(option.as_bytes());
                    match unlisting(&full, &decoded, old, option) {
                        Some(Unlisting::Written(written)) => {
                            self.pending.clear();
                            return Ok(Choice::Unlisted { written });
                        }
                        Some(Unlisting::Keep(from)) => {
                            self.pending.drain(..from);
                            return Ok(Choice::Unlisted { written: String::new() });
                        }
                        // The decoded bytes do not match the text: the model
                        // is taken at its word and the best option is chosen.
                        None => {}
                    }
                }
                probability *= weighing.share;
                next[weighing.best]
            };
            alive.retain(|&option| sequences[option].get(position) == Some(&token));
            position += 1;
        }

        let chosen = alive[0];
        {
            let vocab = self.model.engine.model().vocab();
            self.pending.clear();
            for &token in &sequences[chosen][moved..] {
                vocab.token_to_piece_into(token, &mut self.pending, false, None);
            }
        }
        Ok(Choice::Listed { index: chosen, probability })
    }

    /// Lets the model write a value of the given form, at most `max_chars`
    /// characters, and returns it.
    ///
    /// The model writes until it picks a token that ends the value (a closing
    /// quote, a comma, a brace, ...), which is not part of the answer: the
    /// caller writes that part itself with [`Steps::fixed`]. Each token that
    /// is written is decoded in the next model call. If the value reaches
    /// `max_chars` characters, it is cut to exactly that many, and the cut
    /// text is kept as text, so the answer never contains characters the
    /// model did not get to see.
    ///
    /// `max_chars == 0` returns an empty string without a model call.
    ///
    /// # Errors
    ///
    /// * [`Error::Cancelled`] when `cancel` was set;
    /// * [`Error::ContextOverflow`] if the answer no longer fits the context
    ///   window;
    /// * [`Error::OutOfMemory`] / [`Error::Backend`] if llama.cpp fails.
    pub fn write(
        &mut self,
        free: Free,
        max_chars: usize,
        cancel: &AtomicBool,
    ) -> Result<String, Error> {
        if max_chars == 0 {
            return Ok(String::new());
        }
        let classes = self.model.token_classes();
        let table = classes.for_kind(free);
        {
            let vocab = self.model.engine.model().vocab();
            tokenize_bytes(&vocab, &self.model.added, &self.pending, &mut self.queue);
        }
        self.pending.clear();

        let mut out = String::new();
        let mut assembler = Utf8Assembler::default();
        let mut chars = 0;
        let mut piece = Vec::with_capacity(32);
        loop {
            self.flush(cancel)?;
            // A number has at least one character: where a model would put
            // a space before it, the space must not end it.
            let may_end = free == Free::Text || !out.is_empty();
            let best = {
                let (_, context) = self.model.engine.parts();
                let logits = current_logits(context, self.logits_index)?;
                best_writable(logits, table, may_end)
            };
            let Some(index) = best else { break };
            if table.get(index) == Some(&Class::Ends) {
                break;
            }
            let token = token_at(index);
            self.queue.push(token);
            piece.clear();
            self.model.engine.model().vocab().token_to_piece_into(token, &mut piece, false, None);
            let start = out.len();
            assembler.push(&piece, &mut out);
            chars += out[start..].chars().count();
            if chars >= max_chars {
                let keep = if chars > max_chars { chars_end(&out, max_chars) } else { out.len() };
                out.truncate(keep);
                // The last token is not decoded: its text becomes pending
                // text instead, so the model never sees what the answer cut.
                self.queue.pop();
                self.pending.extend_from_slice(&out.as_bytes()[start..]);
                break;
            }
        }
        assembler.finish();
        Ok(out)
    }

    /// Decodes the queued tokens, so that the logits follow the last of them.
    ///
    /// Checks `cancel` first and does nothing for an empty queue. On a decode
    /// error the queue is dropped and no logits remain until the next
    /// successful flush.
    fn flush(&mut self, cancel: &AtomicBool) -> Result<(), Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if self.queue.is_empty() {
            return Ok(());
        }
        let context_tokens = self.model.info.context_tokens;
        let total = self.model.cached.len() + self.queue.len();
        if total > context_tokens as usize {
            return Err(Error::ContextOverflow { prompt_tokens: total, context_tokens });
        }
        let Model { engine, cached, batch, batch_capacity, .. } = &mut *self.model;
        let (_, context) = engine.parts();
        let decoded = decode_queue(
            context,
            cached,
            batch,
            *batch_capacity,
            &self.queue,
            &mut self.decode_calls,
        );
        self.queue.clear();
        match decoded {
            Ok(row) => {
                self.logits_index = row;
                Ok(())
            }
            Err(error) => {
                self.logits_index = -1;
                Err(error)
            }
        }
    }
}

/// Decodes `queue` after the tokens in the cache, in batches of `capacity`
/// tokens. Logits are wanted for the last token only. Returns the batch row
/// of those logits.
fn decode_queue(
    context: &mut LlamaContext<'_>,
    cached: &mut Vec<LlamaToken>,
    batch: &mut LlamaBatch<'_>,
    capacity: usize,
    queue: &[LlamaToken],
    calls: &mut u32,
) -> Result<i32, Error> {
    let chunks = queue.len().div_ceil(capacity);
    for (index, chunk) in queue.chunks(capacity).enumerate() {
        batch.clear();
        let last_chunk = index + 1 == chunks;
        for (offset, &token) in chunk.iter().enumerate() {
            let wants_logits = last_chunk && offset + 1 == chunk.len();
            add_to_batch(batch, token, cached.len() + offset, wants_logits)?;
        }
        decode(context, batch, cached)?;
        cached.extend_from_slice(chunk);
        *calls += 1;
    }
    Ok(batch.n_tokens() - 1)
}

/// The logits of batch `row`, or an error when no row is current.
fn current_logits<'c>(context: &'c LlamaContext<'_>, row: i32) -> Result<&'c [f32], Error> {
    if row < 0 {
        return Err(Error::Backend("an earlier error left the answer without logits".into()));
    }
    Ok(context.get_logits_ith(row))
}

/// Tokenizes `bytes` as message content (see [`tokenize_content`]). Bytes
/// that are not valid UTF-8, such as a character cut by a token boundary, are
/// tokenized as they are; they cannot hold a whole added token.
fn tokenize_bytes(
    vocab: &LlamaVocab<'_>,
    added: &AddedTokens,
    bytes: &[u8],
    tokens: &mut Vec<LlamaToken>,
) {
    let valid = match std::str::from_utf8(bytes) {
        Ok(text) => {
            tokenize_content(vocab, added, text, tokens);
            return;
        }
        Err(error) => error.valid_up_to(),
    };
    let (head, tail) = bytes.split_at(valid);
    if let Ok(text) = std::str::from_utf8(head) {
        tokenize_content(vocab, added, text, tokens);
    }
    vocab.tokenize_into(tail, tokens, false, false);
}

/// How a token may be used in a free value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// The value ends here; the token is not part of it.
    Ends,
    /// The token may be written.
    Allowed,
    /// The token may not be written.
    Blocked,
}

/// The class of every token of the vocabulary, for both kinds of free value.
pub(crate) struct TokenClasses {
    text: Vec<Class>,
    number: Vec<Class>,
}

impl TokenClasses {
    /// The class of each token index for `free`.
    fn for_kind(&self, free: Free) -> &[Class] {
        match free {
            Free::Text => &self.text,
            Free::Number => &self.number,
        }
    }
}

/// Classes of every token of a vocabulary of `count` tokens.
pub(crate) fn build_token_classes(vocab: &LlamaVocab<'_>, count: usize) -> TokenClasses {
    let mut text = Vec::with_capacity(count);
    let mut number = Vec::with_capacity(count);
    let mut piece = Vec::with_capacity(32);
    for index in 0..count {
        let token = token_at(index);
        piece.clear();
        vocab.token_to_piece_into(token, &mut piece, false, None);
        let eog = vocab.is_eog(token);
        text.push(text_class(&piece, eog));
        number.push(number_class(&piece, eog));
    }
    TokenClasses { text, number }
}

/// The class of a token in a JSON string: it ends the string at `"` or at an
/// end of generation; plain characters are written; the rest is blocked.
fn text_class(piece: &[u8], eog: bool) -> Class {
    if eog || piece.first() == Some(&b'"') {
        Class::Ends
    } else if !piece.is_empty()
        && !piece.iter().any(|&b| b == b'"' || b == b'\\' || b < 0x20 || b == 0x7f)
    {
        Class::Allowed
    } else {
        Class::Blocked
    }
}

/// The class of a token in a bare number: it ends the number at a separator,
/// a space, a line break or an end of generation; digits, `.` and `-` are
/// written; the rest is blocked.
fn number_class(piece: &[u8], eog: bool) -> Class {
    if eog
        || piece
            .first()
            .is_some_and(|&first| matches!(first, b',' | b'}' | b'"' | b' ' | b'\n' | b'\r'))
    {
        Class::Ends
    } else if !piece.is_empty()
        && piece.iter().all(|&b| b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        Class::Allowed
    } else {
        Class::Blocked
    }
}

/// The token a free value continues with: the overall arg-max when it may be
/// written or ends the value, otherwise the best of those tokens. Without
/// `may_end` only tokens that may be written count. `None` when no token
/// qualifies.
fn best_writable(logits: &[f32], table: &[Class], may_end: bool) -> Option<usize> {
    let usable = |index: usize| {
        table.get(index).is_some_and(|class| match class {
            Class::Allowed => true,
            Class::Ends => may_end,
            Class::Blocked => false,
        })
    };
    if let Some(index) = argmax(logits)
        && usable(index)
    {
        return Some(index);
    }
    let mut best: Option<(usize, f32)> = None;
    for (index, &logit) in logits.iter().enumerate() {
        if !logit.is_nan() && usable(index) && best.is_none_or(|(_, top)| logit > top) {
            best = Some((index, logit));
        }
    }
    best.map(|(index, _)| index)
}

/// What the logits say about the tokens a decision allows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Weighing {
    /// Position in the allowed tokens of the one with the highest logit (the
    /// first one on a tie).
    best: usize,
    /// The share of `best` among the allowed tokens alone.
    share: f32,
    /// The share of all allowed tokens in the distribution over the whole
    /// vocabulary; `1.0` when it was not asked for.
    listed: f32,
}

/// Weighs the `allowed` tokens against the full `logits`. NaN logits count as
/// absent. `None` when no allowed token has a finite logit.
fn weigh(logits: &[f32], allowed: &[LlamaToken], with_listed: bool) -> Option<Weighing> {
    let scores: Vec<Option<f32>> = allowed
        .iter()
        .map(|token| {
            usize::try_from(token.0)
                .ok()
                .and_then(|index| logits.get(index))
                .copied()
                .filter(|logit| !logit.is_nan())
        })
        .collect();
    let mut best: Option<(usize, f32)> = None;
    for (position, score) in scores.iter().enumerate() {
        if let Some(logit) = *score
            && best.is_none_or(|(_, top)| logit > top)
        {
            best = Some((position, logit));
        }
    }
    let (best, top) = best.filter(|(_, top)| top.is_finite())?;
    let total: f32 = scores.iter().flatten().map(|logit| (logit - top).exp()).sum();
    let listed = if with_listed {
        let peak = logits
            .iter()
            .copied()
            .filter(|logit| !logit.is_nan())
            .fold(f32::NEG_INFINITY, f32::max);
        let everything: f32 =
            logits.iter().filter(|logit| !logit.is_nan()).map(|logit| (logit - peak).exp()).sum();
        let mine: f32 = scores.iter().flatten().map(|logit| (logit - peak).exp()).sum();
        mine / everything
    } else {
        1.0
    };
    Some(Weighing { best, share: 1.0 / total, listed })
}

/// What an unlisted decision answers.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unlisting {
    /// The start of the option that is already part of the answer.
    Written(String),
    /// Nothing of the options is part of the answer; the pending text keeps
    /// its bytes from this index on.
    Keep(usize),
}

/// The answer to an unlisted decision. `full` is the pending text followed by
/// the option, `decoded` the bytes of the tokens decoded in this call, and
/// `old` the length of the pending text before the call. `None` when the
/// decoded bytes are not a prefix of `full`, or when the decoded bytes end
/// inside a character of the option.
fn unlisting(full: &[u8], decoded: &[u8], old: usize, option: &str) -> Option<Unlisting> {
    if !full.starts_with(decoded) {
        return None;
    }
    if decoded.len() < old {
        return Some(Unlisting::Keep(decoded.len()));
    }
    let written = option.get(..decoded.len() - old)?;
    Some(Unlisting::Written(written.to_owned()))
}

/// The byte index after the first `max_chars` characters of `text`, or the
/// length of `text` when it is shorter.
fn chars_end(text: &str, max_chars: usize) -> usize {
    text.char_indices().nth(max_chars).map_or(text.len(), |(index, _)| index)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn tokens(ids: &[i32]) -> Vec<LlamaToken> {
        ids.iter().copied().map(LlamaToken::new).collect()
    }

    #[test]
    fn weigh_takes_the_best_allowed_token_and_its_shares() {
        // Token 3 is the best overall, but only 0, 1 and 2 are allowed.
        let logits = [0.0, 1.0, 1.0, 5.0];
        let weighing = weigh(&logits, &tokens(&[0, 1, 2]), true).unwrap();
        assert_eq!(weighing.best, 1, "the first of two equal logits");
        let e = |x: f32| x.exp();
        let share = e(1.0 - 1.0) / (e(0.0 - 1.0) + e(1.0 - 1.0) + e(1.0 - 1.0));
        assert!((weighing.share - share).abs() < 1e-5, "{weighing:?}");
        let listed = (e(0.0) + e(1.0) + e(1.0)) / (e(0.0) + e(1.0) + e(1.0) + e(5.0));
        assert!((weighing.listed - listed).abs() < 1e-5, "{weighing:?}");
    }

    #[test]
    fn weigh_without_listed_skips_the_vocabulary_sum() {
        let weighing = weigh(&[2.0, 0.0], &tokens(&[0, 1]), false).unwrap();
        assert!((weighing.listed - 1.0).abs() < 1e-6);
        assert_eq!(weighing.best, 0);
        assert!((weighing.share - 1.0 / (1.0 + f32::exp(-2.0))).abs() < 1e-6);
    }

    #[test]
    fn weigh_ignores_nan_and_out_of_range_tokens() {
        let logits = [f32::NAN, 0.5, 0.5];
        let weighing = weigh(&logits, &tokens(&[0, 9, 2]), true).unwrap();
        assert_eq!(weighing.best, 2, "the NaN and the missing token are skipped");
        assert!((weighing.share - 1.0).abs() < 1e-6, "only one usable token: {weighing:?}");
        assert!(weigh(&logits, &tokens(&[0, 9]), true).is_none());
        assert!(weigh(&logits, &[], true).is_none());
    }

    #[test]
    fn best_writable_prefers_the_overall_arg_max_when_it_may_be_written() {
        let table = [Class::Allowed, Class::Blocked, Class::Ends, Class::Allowed];
        assert_eq!(best_writable(&[0.1, 0.2, 0.3, 0.9], &table, true), Some(3));
        // The overall best is blocked: the best of the rest wins, here the ending.
        assert_eq!(best_writable(&[0.1, 9.0, 0.3, 0.2], &table, true), Some(2));
        assert_eq!(best_writable(&[9.0, 0.2, 0.3, 0.2], &[Class::Blocked; 4], true), None);
        assert_eq!(best_writable(&[f32::NAN], &[Class::Allowed], true), None);
        // Before anything is written a number cannot end.
        assert_eq!(best_writable(&[0.1, 9.0, 0.3, 0.2], &table, false), Some(3));
        assert_eq!(best_writable(&[0.1, 0.2, 9.0, 0.2], &table, false), Some(3));
    }

    #[test]
    fn text_classes_end_at_quotes_and_accept_plain_characters() {
        assert_eq!(text_class(b"\"", false), Class::Ends);
        assert_eq!(text_class(b"\",", false), Class::Ends);
        assert_eq!(text_class(b"x", true), Class::Ends, "end of generation");
        assert_eq!(text_class(b"ACME", false), Class::Allowed);
        assert_eq!(text_class(b" Tools", false), Class::Allowed);
        assert_eq!(text_class(b"a\"", false), Class::Blocked);
        assert_eq!(text_class(b"\\n", false), Class::Blocked);
        assert_eq!(text_class(b"\n", false), Class::Blocked);
        assert_eq!(text_class(b"\x7f", false), Class::Blocked);
        assert_eq!(text_class(b"", false), Class::Blocked);
        assert_eq!(text_class("ü".as_bytes(), false), Class::Allowed);
    }

    #[test]
    fn number_classes_end_at_separators_and_accept_digits() {
        assert_eq!(number_class(b"49", false), Class::Allowed);
        assert_eq!(number_class(b"-", false), Class::Allowed);
        assert_eq!(number_class(b".", false), Class::Allowed);
        assert_eq!(number_class(b",", false), Class::Ends);
        assert_eq!(number_class(b"}", false), Class::Ends);
        assert_eq!(number_class(b"\"", false), Class::Ends);
        assert_eq!(number_class(b" 4", false), Class::Ends);
        assert_eq!(number_class(b"\n", false), Class::Ends);
        assert_eq!(number_class(b"4", true), Class::Ends, "end of generation");
        assert_eq!(number_class(b"4a", false), Class::Blocked);
        assert_eq!(number_class(b"e", false), Class::Blocked);
        assert_eq!(number_class(b"", false), Class::Blocked);
    }

    #[test]
    fn unlisting_answers_from_the_decoded_bytes() {
        // Pending `{"total":` (old = 9) and option `49.00}`; the call decoded
        // all of the pending text and the first "4" of the option.
        let pending = b"{\"total\":";
        let option = "49.00}";
        let mut full = pending.to_vec();
        full.extend_from_slice(option.as_bytes());
        let decoded = &full[..10];
        assert_eq!(
            unlisting(&full, decoded, pending.len(), option),
            Some(Unlisting::Written("4".into()))
        );
        // Only part of the pending text was decoded: it keeps the rest.
        assert_eq!(unlisting(&full, &full[..4], pending.len(), option), Some(Unlisting::Keep(4)));
        // Decoded bytes that are not the text: no answer.
        assert_eq!(unlisting(&full, b"{\"x", pending.len(), option), None);
        // Decoded bytes that end inside a character of the option: no answer.
        let accented = "é1";
        let mut full = b"ab".to_vec();
        full.extend_from_slice(accented.as_bytes());
        assert_eq!(unlisting(&full, &full[..3], 2, accented), None);
    }

    #[test]
    fn chars_end_cuts_on_character_boundaries() {
        assert_eq!(chars_end("abc", 2), 2);
        assert_eq!(chars_end("abc", 3), 3);
        assert_eq!(chars_end("abc", 9), 3);
        assert_eq!(chars_end("Grüße", 3), 4);
        assert_eq!(&"Grüße"[..chars_end("Grüße", 3)], "Grü");
        assert_eq!(chars_end("🎉🎉", 1), 4);
        assert_eq!(chars_end("", 0), 0);
    }
}
