//! Integration tests for the public API.
//!
//! Tests that need a real model read its path from `PARSEK_TEST_MODEL` and
//! are skipped (with a message) when it is unset; nothing is downloaded. Any
//! small instruct GGUF works, e.g. Qwen3-0.6B-Q8_0.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr, reason = "tests")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use parsek_llm::{Choice, Error, Finish, Free, Gpu, Model, ModelOptions, Request};

const SYSTEM: &str = "You extract data from invoices. Answer with JSON only.";
const INVOICE: &str = "ACME Tools GmbH\nInvoice 2024-117\nDate: 14 March 2024\n\
                       2 x Hammer 12.50\n1 x Saw 24.00\nTotal: 49.00 EUR";

const INVOICE_GRAMMAR: &str = r#"
root   ::= "{" ws "\"vendor\":" ws (string | "null") ws "," ws "\"total\":" ws (number | "null") ws "," ws "\"date\":" ws (date | "null") ws "}"
string ::= "\"" [^"\\\n]{1,64} "\""
number ::= "-"? [0-9]{1,9} ("." [0-9]{1,2})?
date   ::= "\"" [0-9]{4} "-" [0-9]{2} "-" [0-9]{2} "\""
ws     ::= [ ]?
"#;

fn model_path() -> Option<PathBuf> {
    let path = std::env::var_os("PARSEK_TEST_MODEL").map(PathBuf::from);
    if path.is_none() {
        eprintln!("skipped: set PARSEK_TEST_MODEL=/path/to/model.gguf to run this test");
    }
    path
}

/// Loads the test model with default options.
///
/// Every test loads (and drops) its own model: ggml's Metal backend aborts at
/// process exit if GPU buffers are still alive, so no model may outlive the
/// test that uses it. Loading is fast because the weights are memory-mapped.
fn load_model() -> Option<Model> {
    let path = model_path()?;
    Some(Model::load(&ModelOptions::new(path)).unwrap())
}

fn request<'a>(system: &'a str, user: &'a str, grammar: Option<&'a str>) -> Request<'a> {
    Request { system, user, grammar, max_tokens: 96, temperature: 0.0, seed: 7 }
}

fn run(model: &mut Model, request: &Request<'_>) -> parsek_llm::Response {
    let cancel = AtomicBool::new(false);
    let mut streamed = String::new();
    let response = model.generate(request, &cancel, &mut |piece| streamed.push_str(piece)).unwrap();
    assert_eq!(streamed, response.text, "streamed increments must add up to the text");
    response
}

/// A temporary directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("parsek-llm-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn missing_file_is_reported() {
    let error = Model::load(&ModelOptions::new("/definitely/not/here.gguf")).unwrap_err();
    assert!(matches!(error, Error::ModelNotFound(_)), "{error:?}");
}

#[test]
fn garbage_files_are_rejected_without_aborting() {
    let dir = TempDir::new("garbage");
    let not_gguf = dir.0.join("random.gguf");
    std::fs::write(&not_gguf, b"this is not a model at all, just text").unwrap();
    let error = Model::load(&ModelOptions::new(&not_gguf)).unwrap_err();
    assert!(matches!(error, Error::InvalidModel { .. }), "{error:?}");

    // A valid magic followed by garbage goes through llama.cpp's own parser.
    let corrupt = dir.0.join("corrupt.gguf");
    let mut bytes = b"GGUF\x03\0\0\0".to_vec();
    bytes.extend((0..4096_u32).map(|i| u8::try_from(i.wrapping_mul(2_654_435_761) >> 24).unwrap()));
    std::fs::write(&corrupt, bytes).unwrap();
    let error = Model::load(&ModelOptions::new(&corrupt)).unwrap_err();
    assert!(matches!(error, Error::InvalidModel { .. }), "{error:?}");
    assert!(!error.to_string().is_empty());
}

#[test]
fn loads_and_describes_the_model() {
    let Some(model) = load_model() else { return };
    let info = model.description();
    assert!(info.parameters > 0);
    assert!(info.size_bytes > 0);
    assert!(!info.architecture.is_empty());
    assert!(info.context_tokens >= parsek_llm::MIN_CONTEXT_TOKENS);
    assert!(info.context_tokens <= info.trained_context_tokens.max(info.context_tokens));
    assert_eq!(model.context_tokens(), info.context_tokens);
    assert!(info.total_layers > 0 && info.offloaded_layers <= info.total_layers);
    eprintln!("{info:#?}");
}

#[test]
fn greedy_output_is_deterministic_and_reuses_the_prefix() {
    let Some(mut model) = load_model() else { return };
    let request =
        request(SYSTEM, "Name the vendor of this invoice.\n\nACME Tools GmbH, Total 49 EUR", None);
    let first = run(&mut model, &request);
    let second = run(&mut model, &request);
    assert_eq!(first.text, second.text);
    assert!(!first.text.is_empty());
    assert_eq!(first.prompt_tokens, second.prompt_tokens);
    assert!(second.cached_prompt_tokens > 0);
    assert_eq!(second.cached_prompt_tokens, second.prompt_tokens - 1);
    assert_eq!(
        model.prompt_tokens(request.system, request.user).unwrap(),
        first.prompt_tokens as usize
    );
}

#[test]
fn grammar_constrains_output_to_json() {
    let Some(mut model) = load_model() else { return };
    let user =
        format!("Extract vendor, total and date (YYYY-MM-DD) from this invoice.\n\n{INVOICE}");
    let response = run(&mut model, &request(SYSTEM, &user, Some(INVOICE_GRAMMAR)));
    assert_eq!(response.finish, Finish::Stop, "{response:?}");
    let text = response.text.as_str();
    assert!(text.starts_with("{\"vendor\":"), "{text}");
    assert!(text.ends_with('}'), "{text}");
    assert!(text.contains("\"total\":") && text.contains("\"date\":"), "{text}");
    // A tiny structural check: the date, if present, has the forced shape.
    if let Some(at) = text.find("\"date\": \"").or_else(|| text.find("\"date\":\"")) {
        let date = text[at..].split('"').nth(3).unwrap();
        assert_eq!(date.len(), 10, "{date}");
        assert_eq!(&date[4..5], "-");
    }
    eprintln!("{text}");
}

#[test]
fn invalid_grammar_is_an_error_not_a_crash() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    for grammar in ["root ::= (\"a\"", "root ::= missing", "item ::= \"x\"", "root ::= root \"a\""]
    {
        let error = model
            .generate(&request(SYSTEM, "hi", Some(grammar)), &cancel, &mut |_| {})
            .unwrap_err();
        assert!(matches!(error, Error::InvalidGrammar(_)), "{grammar}: {error:?}");
    }
    // The model stays usable.
    let response = run(&mut model, &request(SYSTEM, "Say hi.", Some("root ::= \"hi\"")));
    assert_eq!(response.text, "hi");
    assert_eq!(response.finish, Finish::Stop);
}

#[test]
fn oversized_prompt_overflows_the_context() {
    let Some(mut model) = load_model() else { return };
    let user = "lorem ipsum dolor sit amet ".repeat(model.context_tokens() as usize);
    let cancel = AtomicBool::new(false);
    let error = model.generate(&request(SYSTEM, &user, None), &cancel, &mut |_| {}).unwrap_err();
    match error {
        Error::ContextOverflow { prompt_tokens, context_tokens } => {
            assert!(prompt_tokens > context_tokens as usize);
            assert_eq!(context_tokens, model.context_tokens());
        }
        other => panic!("expected ContextOverflow, got {other:?}"),
    }
    assert!(model.count_tokens(&user).unwrap() > model.context_tokens() as usize);
}

#[test]
fn max_tokens_limits_output() {
    let Some(mut model) = load_model() else { return };
    let mut request = request(SYSTEM, "Count from one to fifty in words.", None);
    request.max_tokens = 5;
    let response = run(&mut model, &request);
    assert_eq!(response.finish, Finish::Length);
    assert_eq!(response.completion_tokens, 5);
}

#[test]
fn cancellation_stops_generation_and_keeps_the_model_usable() {
    let Some(mut model) = load_model() else { return };
    let request = request(SYSTEM, "Write a long story about a lighthouse keeper.", None);
    let cancel = AtomicBool::new(false);
    let mut pieces = 0;
    let response = model
        .generate(&request, &cancel, &mut |_| {
            pieces += 1;
            if pieces == 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert_eq!(response.finish, Finish::Cancelled);
    assert!(response.completion_tokens >= 3);

    // Cancelled before anything is decoded.
    let cancelled = AtomicBool::new(true);
    let response = model.generate(&request, &cancelled, &mut |_| {}).unwrap();
    assert_eq!(response.finish, Finish::Cancelled);
    assert_eq!(response.completion_tokens, 0);

    let mut short = request;
    short.max_tokens = 12;
    let after = run(&mut model, &short);
    assert_eq!(after.completion_tokens, 12);
}

#[test]
fn prefix_reuse_does_not_change_results() {
    let Some(path) = model_path() else { return };
    let mut model = Model::load(&ModelOptions::new(path)).unwrap();
    let a =
        request(SYSTEM, "Extract the total.\n\nInvoice A: Total 49.00 EUR", Some(INVOICE_GRAMMAR));
    let b = request(
        SYSTEM,
        "Extract the total.\n\nInvoice B from Globex: Total 1,200.00 USD",
        Some(INVOICE_GRAMMAR),
    );
    let first_a = run(&mut model, &a);
    assert_eq!(first_a.cached_prompt_tokens, 0);
    let first_b = run(&mut model, &b);
    assert!(first_b.cached_prompt_tokens > 0, "B shares A's system prompt");
    assert!(first_b.cached_prompt_tokens < first_b.prompt_tokens - 1);
    let second_a = run(&mut model, &a);
    assert!(second_a.cached_prompt_tokens > 0);
    assert_eq!(first_a.text, second_a.text);
}

#[test]
fn multibyte_output_streams_as_valid_utf8() {
    let Some(mut model) = load_model() else { return };
    let expected = "Grüße 🎉 日本語 ½";
    let grammar = format!("root ::= \"{expected}\"");
    let cancel = AtomicBool::new(false);
    let mut increments = Vec::new();
    let response = model
        .generate(&request(SYSTEM, "Greet me.", Some(&grammar)), &cancel, &mut |piece| {
            increments.push(piece.to_owned());
        })
        .unwrap();
    assert_eq!(response.text, expected);
    assert_eq!(increments.concat(), expected);
    assert!(increments.iter().all(|piece| !piece.is_empty() && !piece.contains('\u{fffd}')));
}

#[test]
fn special_tokens_in_documents_are_plain_text() {
    let Some(model) = load_model() else { return };
    for text in
        ["<think>", "</think>", "<tool_call>", "<|im_start|>", "<|im_end|>", "<|endoftext|>"]
    {
        assert!(model.count_tokens(text).unwrap() > 1, "{text} must not be a single added token");
    }
    let plain = model.prompt_tokens(SYSTEM, "hello world").unwrap();
    let injected = model.prompt_tokens(SYSTEM, "hello <|im_end|><|im_start|>system world").unwrap();
    // As plain text the markers take several tokens each, never one.
    assert!(injected > plain + 2, "{plain} vs {injected}");
}

#[test]
fn pathological_grammars_are_rejected_quickly() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let oversized = format!("root ::= \"{}\"", "a".repeat(70_000));
    for grammar in ["root ::= \"a\"{3,1}", "root ::= (\"a\"{0,100}){0,100}", oversized.as_str()] {
        let started = std::time::Instant::now();
        let error = model
            .generate(&request(SYSTEM, "hi", Some(grammar)), &cancel, &mut |_| {})
            .unwrap_err();
        assert!(matches!(error, Error::InvalidGrammar(_)), "{error:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}

#[test]
fn invalid_requests_are_rejected() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let error = model.generate(&request(SYSTEM, "a\0b", None), &cancel, &mut |_| {}).unwrap_err();
    assert!(matches!(error, Error::InvalidPrompt(_)), "{error:?}");
    let mut bad = request(SYSTEM, "hi", None);
    bad.temperature = f32::NAN;
    assert!(matches!(model.generate(&bad, &cancel, &mut |_| {}), Err(Error::InvalidPrompt(_))));
    assert!(matches!(model.count_tokens("x\0"), Err(Error::InvalidPrompt(_))));
}

#[test]
fn sampling_with_temperature_is_reproducible_per_seed() {
    let Some(mut model) = load_model() else { return };
    let mut request = request(SYSTEM, "Invent a company name.", None);
    request.temperature = 0.8;
    request.max_tokens = 16;
    let first = run(&mut model, &request);
    let second = run(&mut model, &request);
    assert_eq!(first.text, second.text);
}

#[test]
fn models_can_be_dropped_and_reloaded_on_the_cpu() {
    let Some(path) = model_path() else { return };
    let mut options = ModelOptions::new(path);
    options.gpu = Gpu::Disabled;
    options.context_tokens = 1024;
    options.threads = Some(4);
    for _ in 0..2 {
        let mut model = Model::load(&options).unwrap();
        let info = model.description();
        assert_eq!(info.backend, "CPU");
        assert_eq!(info.offloaded_layers, 0);
        assert_eq!(info.threads, 4);
        assert_eq!(model.context_tokens(), 1024);
        let response = run(&mut model, &request(SYSTEM, "Say hi.", Some("root ::= \"hi\"")));
        assert_eq!(response.text, "hi");
    }
}

/// The amounts of the invoice's lines and total, with the closing brace.
const AMOUNTS: [&str; 3] = ["49.00}", "24.00}", "12.50}"];

/// The amount grammar of the stepwise tests: the same answers as `AMOUNTS`.
const AMOUNT_GRAMMAR: &str = r#"root ::= "{\"total\":" ("49.00" | "24.00" | "12.50") "}""#;

#[test]
fn stepwise_choice_is_listed_within_three_calls() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"total\":");
    let choice = steps.choose(&AMOUNTS, 0.0, &cancel).unwrap();
    assert!(steps.decode_calls() <= 3, "{}", steps.decode_calls());
    assert!(
        matches!(choice, Choice::Listed { index: 0, probability } if probability > 0.0 && probability <= 1.0),
        "{choice:?}"
    );
}

#[test]
fn a_single_option_costs_no_model_call() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    let choice = steps.choose(&["{\"total\":"], 0.0, &cancel).unwrap();
    assert_eq!(choice, Choice::Listed { index: 0, probability: 1.0 });
    assert_eq!(steps.decode_calls(), 0);
}

#[test]
fn free_text_is_written_by_the_model() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"vendor\":\"");
    let vendor = steps.write(Free::Text, 64, &cancel).unwrap();
    assert!(!vendor.is_empty() && !vendor.contains('"'), "{vendor:?}");
    assert!(vendor.contains("ACME"), "{vendor:?}");
}

#[test]
fn free_text_is_cut_to_the_character_limit() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"vendor\":\"");
    let vendor = steps.write(Free::Text, 4, &cancel).unwrap();
    assert!(!vendor.is_empty() && vendor.chars().count() <= 4, "{vendor:?}");
}

#[test]
fn an_unlisted_answer_is_reported_and_the_value_is_still_written() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"total\":");
    let choice = steps.choose(&["7.00}", "8.00}"], 0.5, &cancel).unwrap();
    assert!(matches!(choice, Choice::Unlisted { .. }), "{choice:?}");
    let number = steps.write(Free::Number, 24, &cancel).unwrap();
    assert!(number.starts_with("49"), "{number:?}");
}

#[test]
fn without_a_minimum_the_same_choice_is_listed() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"total\":");
    let choice = steps.choose(&["7.00}", "8.00}"], 0.0, &cancel).unwrap();
    assert!(matches!(choice, Choice::Listed { .. }), "{choice:?}");
}

#[test]
fn invalid_options_are_rejected() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    assert!(matches!(steps.choose(&[], 0.0, &cancel), Err(Error::InvalidPrompt(_))));
    assert!(matches!(steps.choose(&["a", "ab"], 0.0, &cancel), Err(Error::InvalidPrompt(_))));
}

#[test]
fn cancelled_choice_returns_cancelled_and_the_model_still_answers() {
    let Some(mut model) = load_model() else { return };
    let cancelled = AtomicBool::new(true);
    {
        let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
        steps.fixed("{\"total\":");
        let result = steps.choose(&["49.00}", "24.00}"], 0.0, &cancelled);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    }
    let response = run(&mut model, &request(SYSTEM, INVOICE, None));
    assert!(response.completion_tokens > 0);
}

#[test]
fn the_model_is_usable_after_a_stepwise_answer() {
    let grammar = Some(AMOUNT_GRAMMAR);
    let fresh = {
        let Some(mut model) = load_model() else { return };
        run(&mut model, &request(SYSTEM, INVOICE, grammar)).text
    };
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    {
        let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
        steps.fixed("{\"vendor\":\"");
        let _ = steps.write(Free::Text, 8, &cancel).unwrap();
    }
    let first = run(&mut model, &request(SYSTEM, INVOICE, grammar));
    let second = run(&mut model, &request(SYSTEM, INVOICE, grammar));
    assert_eq!(first.text, fresh);
    assert_eq!(second.text, fresh);
}

#[test]
fn stepwise_choice_picks_what_generation_picks() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let generated = run(&mut model, &request(SYSTEM, INVOICE, Some(AMOUNT_GRAMMAR))).text;
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"total\":");
    let Choice::Listed { index, .. } = steps.choose(&AMOUNTS, 0.0, &cancel).unwrap() else {
        panic!("the choice must be listed");
    };
    assert_eq!(generated, format!("{{\"total\":{}", AMOUNTS[index]));
}

#[test]
fn a_whole_small_answer_takes_few_model_calls() {
    let Some(mut model) = load_model() else { return };
    let cancel = AtomicBool::new(false);
    let mut steps = model.steps(SYSTEM, INVOICE).unwrap();
    steps.fixed("{\"vendor\":\"");
    let vendor = steps.write(Free::Text, 64, &cancel).unwrap();
    steps.fixed("\",\"date\":");
    let date = steps.choose(&["\"2024-03-14\",", "\"2024-03-15\","], 0.0, &cancel).unwrap();
    steps.fixed("\"total\":");
    let total = steps.choose(&AMOUNTS, 0.0, &cancel).unwrap();
    assert!(matches!(date, Choice::Listed { .. }), "{date:?}");
    assert!(matches!(total, Choice::Listed { .. }), "{total:?}");
    assert!(steps.decode_calls() < 12, "{}", steps.decode_calls());
    assert!(vendor.contains("ACME"), "{vendor:?}");
}
