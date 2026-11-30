//! Chat templating: turning `(system, user)` into the model's prompt format.
//!
//! # Which renderer
//!
//! GGUF files carry the model's Hugging Face chat template (Jinja source) in
//! `tokenizer.chat_template`. llama.cpp offers two ways to apply it:
//!
//! * `llama_chat_apply_template`, the only one `llama-cpp-2` exposes, does **not**
//!   run the template: it guesses a family from substrings and uses a
//!   hand-written C++ formatter. It knows no `enable_thinking`, so Qwen3 and
//!   `SmolLM3` would start reasoning, and it misses template details of newer
//!   models.
//! * the Jinja engine in llama.cpp's `common` library renders templates
//!   faithfully, but the binding does not expose it.
//!
//! This module therefore renders the embedded template with `minijinja`
//! configured like Hugging Face `transformers` (`trim_blocks`,
//! `lstrip_blocks`, Python string/dict methods, `raise_exception`,
//! `strftime_now`), passing `add_generation_prompt = true` and
//! `enable_thinking = false`. If the template does not compile or render, the
//! legacy llama.cpp formatter is tried; if the model has no template, or both
//! fail, `ChatML` is used and a warning is logged. The template source comes from
//! a downloaded file, so rendering is bounded by minijinja's fuel limit.
//!
//! # Slots instead of content
//!
//! Templates are rendered once, at load time, with placeholder *slots* in
//! place of the system and user text. The result is split into a [`Layout`]:
//! fixed template text interleaved with the two slots. Per request only the
//! texts are inserted, which keeps the hot path free of template evaluation and
//! lets the tokenizer treat template text (where special tokens such as
//! `<|im_start|>` must be recognised) differently from untrusted document text
//! (where they must not), see [`crate::Model::prompt_tokens`]. A side effect is
//! that `strftime_now` reflects the load date.
//!
//! # System prompts and reasoning
//!
//! Templates that reject a system message (Gemma 2 raises an exception) or
//! silently drop it are detected because the system slot does not appear in
//! the output; the system text is then folded into the user turn as
//! `"{system}\n\n{user}"`. If the rendered generation prompt ends inside an
//! open `<think>` block (templates of reasoning-only models pre-open it), the
//! block is closed immediately so the model answers without reasoning.

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use minijinja::syntax::SyntaxConfig;
use minijinja::{Environment, ErrorKind, Value, context};

/// Placeholder rendered in place of the system text.
const SYSTEM_SLOT: &str = "[[parsek-system-slot]]";
/// Placeholder rendered in place of the user text.
const USER_SLOT: &str = "[[parsek-user-slot]]";
/// Instruction budget for one template render; real templates need a few
/// thousand, this only stops runaway loops in a hostile template.
const TEMPLATE_FUEL: u64 = 2_000_000;

/// How the chat prompt is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChatFormat {
    /// The model's embedded Jinja template, rendered faithfully.
    Embedded,
    /// llama.cpp's built-in formatter for the template family detected from
    /// the embedded template (used when the template could not be rendered).
    BuiltIn,
    /// Generic `ChatML`, used because the model has no usable template.
    ChatMlFallback,
}

/// A piece of the prompt layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Part {
    /// Template text; may contain special-token text.
    Template(String),
    /// Where the system text goes.
    System,
    /// Where the user text goes.
    User,
}

/// The prompt with slots for the system and user text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Layout {
    parts: Vec<Part>,
}

impl Layout {
    pub(crate) fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// Splits a template rendered with slots into parts.
    ///
    /// Returns `None` unless the user slot (and the system slot, when
    /// `with_system`) appears exactly once, system before user.
    fn split(rendered: &str, with_system: bool) -> Option<Self> {
        let user_at = single_occurrence(rendered, USER_SLOT)?;
        let mut parts = Vec::with_capacity(5);
        let push_text = |parts: &mut Vec<Part>, text: &str| {
            if !text.is_empty() {
                parts.push(Part::Template(text.to_owned()));
            }
        };
        if with_system {
            let system_at = single_occurrence(rendered, SYSTEM_SLOT)?;
            if system_at > user_at {
                return None;
            }
            push_text(&mut parts, &rendered[..system_at]);
            parts.push(Part::System);
            push_text(&mut parts, &rendered[system_at + SYSTEM_SLOT.len()..user_at]);
        } else {
            if rendered.contains(SYSTEM_SLOT) {
                return None;
            }
            push_text(&mut parts, &rendered[..user_at]);
        }
        parts.push(Part::User);
        let mut tail = rendered[user_at + USER_SLOT.len()..].to_owned();
        close_open_think(&mut tail);
        push_text(&mut parts, &tail);
        Some(Self { parts })
    }
}

fn single_occurrence(haystack: &str, needle: &str) -> Option<usize> {
    let first = haystack.find(needle)?;
    haystack[first + needle.len()..].find(needle).is_none().then_some(first)
}

/// Closes a `<think>` block left open at the end of the generation prompt.
fn close_open_think(tail: &mut String) {
    if let Some(open) = tail.rfind("<think>")
        && !tail[open..].contains("</think>")
    {
        if !tail.ends_with('\n') {
            tail.push('\n');
        }
        tail.push_str("\n</think>\n\n");
    }
}

/// The two prompt layouts of a model.
#[derive(Debug, Clone)]
pub(crate) struct Layouts {
    /// Layout used when the request has a (non-empty) system text.
    pub(crate) with_system: Layout,
    /// Layout used when the request has no system text.
    pub(crate) user_only: Layout,
    /// Renderer that produced the layouts.
    pub(crate) format: ChatFormat,
}

/// Text of the special tokens templates may reference.
#[derive(Debug, Clone, Default)]
pub(crate) struct SpecialTokens {
    pub(crate) bos: String,
    pub(crate) eos: String,
}

/// A rendered prompt, or why it could not be rendered.
type RenderResult = Result<String, String>;

/// Renders a list of `(role, content)` messages, or explains why it cannot.
type Renderer<'a> = dyn Fn(&[(&str, &str)]) -> RenderResult + 'a;

/// Builds the layouts for a model.
///
/// `source` is the embedded Jinja template (if any); `legacy` applies
/// llama.cpp's built-in formatter to the same template.
pub(crate) fn build_layouts(
    source: Option<&str>,
    special: &SpecialTokens,
    legacy: &Renderer<'_>,
) -> Layouts {
    let Some(source) = source else {
        log::warn!("the model has no chat template; falling back to ChatML");
        return chatml_layouts();
    };
    match jinja_renderer(source, special).and_then(|render| layouts_with(&render)) {
        Ok((with_system, user_only)) => {
            return Layouts { with_system, user_only, format: ChatFormat::Embedded };
        }
        Err(error) => log::warn!(
            "the model's chat template cannot be rendered ({error}); trying llama.cpp's built-in \
             formatter"
        ),
    }
    match layouts_with(legacy) {
        Ok((with_system, user_only)) => {
            Layouts { with_system, user_only, format: ChatFormat::BuiltIn }
        }
        Err(error) => {
            log::warn!("no built-in formatter matches the chat template ({error}); using ChatML");
            chatml_layouts()
        }
    }
}

fn chatml_layouts() -> Layouts {
    let render = |messages: &[(&str, &str)]| Ok(render_chatml(messages));
    match layouts_with(&render) {
        Ok((with_system, user_only)) => {
            Layouts { with_system, user_only, format: ChatFormat::ChatMlFallback }
        }
        // ChatML renders every message verbatim, so both slots always appear.
        Err(_) => Layouts {
            with_system: Layout { parts: vec![Part::System, Part::User] },
            user_only: Layout { parts: vec![Part::User] },
            format: ChatFormat::ChatMlFallback,
        },
    }
}

fn layouts_with(render: &Renderer<'_>) -> Result<(Layout, Layout), String> {
    let user_only = Layout::split(&render(&[("user", USER_SLOT)])?, false)
        .ok_or("the template does not render the user message verbatim")?;
    let native = render(&[("system", SYSTEM_SLOT), ("user", USER_SLOT)])
        .ok()
        .and_then(|rendered| Layout::split(&rendered, true));
    let with_system = if let Some(layout) = native {
        layout
    } else {
        log::debug!("the chat template has no usable system role; folding it into the user turn");
        let folded = format!("{SYSTEM_SLOT}\n\n{USER_SLOT}");
        Layout::split(&render(&[("user", &folded)])?, true)
            .ok_or("the template does not render the user message verbatim")?
    };
    Ok((with_system, user_only))
}

/// Renders messages as `ChatML` with an open assistant turn.
pub(crate) fn render_chatml(messages: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (role, content) in messages {
        out.push_str("<|im_start|>");
        out.push_str(role);
        out.push('\n');
        out.push_str(content);
        out.push_str("<|im_end|>\n");
    }
    out.push_str("<|im_start|>assistant\n");
    out
}

fn jinja_renderer(
    source: &str,
    special: &SpecialTokens,
) -> Result<impl Fn(&[(&str, &str)]) -> RenderResult, String> {
    let mut env = Environment::new();
    let syntax = SyntaxConfig::builder()
        .trim_blocks(true)
        .lstrip_blocks(true)
        .build()
        .map_err(|e| e.to_string())?;
    env.set_syntax(syntax);
    env.set_fuel(Some(TEMPLATE_FUEL));
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env.add_function("raise_exception", |message: String| -> Result<Value, minijinja::Error> {
        Err(minijinja::Error::new(ErrorKind::InvalidOperation, message))
    });
    env.add_function("strftime_now", |format: String| strftime(&format, now_utc()));
    env.add_template_owned("chat", replace_generation_blocks(source)).map_err(|e| e.to_string())?;
    let bos = special.bos.clone();
    let eos = special.eos.clone();
    Ok(move |messages: &[(&str, &str)]| {
        let messages: Value = messages
            .iter()
            .map(|&(role, content)| context! { role => role, content => content })
            .collect();
        env.get_template("chat")
            .and_then(|template| {
                template.render(context! {
                    messages => messages,
                    add_generation_prompt => true,
                    enable_thinking => false,
                    bos_token => bos.as_str(),
                    eos_token => eos.as_str(),
                })
            })
            .map_err(|e| e.to_string())
    })
}

/// Rewrites `transformers`' `{% generation %}…{% endgeneration %}` blocks
/// (they only mark assistant tokens for training masks) as `{% if true %}…
/// {% endif %}`, preserving whitespace control, so standard Jinja accepts them.
fn replace_generation_blocks(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(start) = rest.find("{%") {
        let Some(len) = rest[start..].find("%}") else { break };
        let tag = &rest[start..start + len + 2];
        let inner =
            tag[2..tag.len() - 2].trim_matches(|c: char| c == '-' || c == '+' || c.is_whitespace());
        out.push_str(&rest[..start]);
        match inner {
            "generation" => out.push_str(&tag.replacen("generation", "if true", 1)),
            "endgeneration" => out.push_str(&tag.replacen("endgeneration", "endif", 1)),
            _ => out.push_str(tag),
        }
        rest = &rest[start + len + 2..];
    }
    out.push_str(rest);
    out
}

/// A UTC timestamp broken down into calendar fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DateTime {
    year: i64,
    /// 1..=12
    month: u32,
    /// 1..=31
    day: u32,
    /// 0 = Sunday
    weekday: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

fn now_utc() -> DateTime {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    from_unix(i64::try_from(seconds).unwrap_or(0))
}

/// Converts Unix seconds to a civil UTC date (Howard Hinnant's algorithm).
fn from_unix(seconds: i64) -> DateTime {
    let days = seconds.div_euclid(86_400);
    let secs = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    // All narrowing conversions below are of values bounded by construction.
    let small = |v: i64| u32::try_from(v).unwrap_or(0);
    DateTime {
        year,
        month: small(month),
        day: small(day),
        weekday: small((days + 4).rem_euclid(7)),
        hour: small(secs / 3600),
        minute: small(secs % 3600 / 60),
        second: small(secs % 60),
    }
}

/// Formats a date with the `strftime` subset chat templates use.
///
/// Unknown conversion specifiers are copied verbatim.
fn strftime(format: &str, t: DateTime) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] =
        ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let month = MONTHS.get(t.month.saturating_sub(1) as usize).copied().unwrap_or("");
    let weekday = DAYS.get(t.weekday as usize).copied().unwrap_or("");
    let mut out = String::with_capacity(format.len() + 16);
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(&t.year.to_string()),
            Some('y') => {
                let _ = write!(out, "{:02}", t.year.rem_euclid(100));
            }
            Some('m') => {
                let _ = write!(out, "{:02}", t.month);
            }
            Some('d') => {
                let _ = write!(out, "{:02}", t.day);
            }
            Some('e') => {
                let _ = write!(out, "{:2}", t.day);
            }
            Some('B') => out.push_str(month),
            Some('b' | 'h') => out.push_str(month.get(..3).unwrap_or(month)),
            Some('A') => out.push_str(weekday),
            Some('a') => out.push_str(weekday.get(..3).unwrap_or(weekday)),
            Some('H') => {
                let _ = write!(out, "{:02}", t.hour);
            }
            Some('M') => {
                let _ = write!(out, "{:02}", t.minute);
            }
            Some('S') => {
                let _ = write!(out, "{:02}", t.second);
            }
            Some('%') | None => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    fn no_legacy(_: &[(&str, &str)]) -> Result<String, String> {
        Err("unsupported".into())
    }

    fn special() -> SpecialTokens {
        SpecialTokens { bos: "<bos>".into(), eos: "<eos>".into() }
    }

    fn text(s: &str) -> Part {
        Part::Template(s.into())
    }

    /// Reassembles a layout with concrete texts, as the tokenizer sees it.
    fn fill(layout: &Layout, system: &str, user: &str) -> String {
        layout
            .parts()
            .iter()
            .map(|part| match part {
                Part::Template(t) => t.as_str(),
                Part::System => system,
                Part::User => user,
            })
            .collect()
    }

    const CHATML_JINJA: &str = "{% for message in messages %}{{'<|im_start|>' + message['role'] + '\\n' + message['content'] + '<|im_end|>' + '\\n'}}{% endfor %}{% if add_generation_prompt %}{{ '<|im_start|>assistant\\n' }}{% endif %}";

    #[test]
    fn chatml_fallback_renders_system_user_and_generation_prompt() {
        let layouts = build_layouts(None, &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::ChatMlFallback);
        assert_eq!(
            fill(&layouts.with_system, "Be terse.", "Hi"),
            "<|im_start|>system\nBe terse.<|im_end|>\n<|im_start|>user\nHi<|im_end|>\n\
             <|im_start|>assistant\n"
        );
        assert_eq!(
            fill(&layouts.user_only, "", "Hi"),
            "<|im_start|>user\nHi<|im_end|>\n<|im_start|>assistant\n"
        );
        assert_eq!(
            layouts.user_only.parts(),
            [text("<|im_start|>user\n"), Part::User, text("<|im_end|>\n<|im_start|>assistant\n")]
        );
    }

    #[test]
    fn embedded_template_is_rendered_with_jinja() {
        let layouts = build_layouts(Some(CHATML_JINJA), &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::Embedded);
        assert_eq!(
            fill(&layouts.with_system, "S", "U"),
            render_chatml(&[("system", "S"), ("user", "U")])
        );
    }

    #[test]
    fn qwen3_style_template_disables_thinking() {
        let source = "{%- for m in messages %}{{- '<|im_start|>' + m.role + '\\n' + m.content + '<|im_end|>\\n' }}{%- endfor %}{%- if add_generation_prompt %}{{- '<|im_start|>assistant\\n' }}{%- if enable_thinking is defined and enable_thinking is false %}{{- '<think>\\n\\n</think>\\n\\n' }}{%- endif %}{%- endif %}";
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert!(fill(&layouts.user_only, "", "U").ends_with("assistant\n<think>\n\n</think>\n\n"));
    }

    #[test]
    fn pre_opened_think_block_is_closed() {
        let source = "{% for m in messages %}<|{{ m.role }}|>{{ m.content }}{% endfor %}<|assistant|><think>\n";
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert!(
            fill(&layouts.user_only, "", "U").ends_with("<|assistant|><think>\n\n</think>\n\n")
        );
    }

    #[test]
    fn system_rejecting_template_folds_system_into_user() {
        // Gemma 2 style: raises on a system message.
        let source = "{{ bos_token }}{% for m in messages %}{% if m['role'] == 'system' %}{{ raise_exception('System role not supported') }}{% endif %}<start_of_turn>{{ m['role'] }}\n{{ m['content'] | trim }}<end_of_turn>\n{% endfor %}{% if add_generation_prompt %}<start_of_turn>model\n{% endif %}";
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::Embedded);
        assert_eq!(
            fill(&layouts.with_system, "S", "U"),
            "<bos><start_of_turn>user\nS\n\nU<end_of_turn>\n<start_of_turn>model\n"
        );
    }

    #[test]
    fn system_dropping_template_folds_system_into_user() {
        let source = "{% for m in messages %}{% if m.role == 'user' %}[INST]{{ m.content }}[/INST]{% endif %}{% endfor %}";
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert_eq!(fill(&layouts.with_system, "S", "U"), "[INST]S\n\nU[/INST]");
    }

    #[test]
    fn hf_whitespace_and_python_methods_are_supported() {
        let source = "{% for m in messages %}\n  {% if m.content.startswith('[[') and m.get('role') %}\n{{ m.role.upper() }}:{{ m.content.strip() }}\n{% endif %}\n{% endfor %}";
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::Embedded);
        assert_eq!(fill(&layouts.user_only, "", "U"), "USER:U\n");
    }

    #[test]
    fn broken_template_falls_back_to_legacy_then_chatml() {
        let legacy = |messages: &[(&str, &str)]| Ok(render_chatml(messages).replace("im_", "x_"));
        let layouts = build_layouts(Some("{% if %}"), &special(), &legacy);
        assert_eq!(layouts.format, ChatFormat::BuiltIn);
        assert!(fill(&layouts.user_only, "", "U").starts_with("<|x_start|>user"));

        let layouts = build_layouts(Some("{% if %}"), &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::ChatMlFallback);
    }

    #[test]
    fn runaway_template_is_stopped_by_fuel() {
        let source =
            "{% for i in range(100000) %}{% for j in range(100000) %}{% endfor %}{% endfor %}";
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::ChatMlFallback);
    }

    #[test]
    fn split_requires_each_slot_exactly_once_in_order() {
        assert!(Layout::split(&format!("{USER_SLOT}{USER_SLOT}"), false).is_none());
        assert!(Layout::split(&format!("{USER_SLOT}{SYSTEM_SLOT}"), true).is_none());
        assert!(Layout::split(&format!("{SYSTEM_SLOT}{USER_SLOT}"), false).is_none());
        assert_eq!(
            Layout::split(&format!("a{SYSTEM_SLOT}b{USER_SLOT}"), true).map(|l| l.parts),
            Some(vec![text("a"), Part::System, text("b"), Part::User])
        );
    }

    /// Renders real chat templates (`*.jinja` files in the directory named by
    /// `PARSEK_TEST_TEMPLATES`, e.g. downloaded from Hugging Face) and prints
    /// the prompts; skipped when the variable is unset.
    #[test]
    #[allow(clippy::print_stderr, reason = "shows the rendered prompts for review")]
    fn renders_external_templates() {
        let Some(dir) = std::env::var_os("PARSEK_TEST_TEMPLATES") else {
            eprintln!("skipped: set PARSEK_TEST_TEMPLATES=/dir/with/*.jinja to run this test");
            return;
        };
        let mut paths: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jinja"))
            .collect();
        paths.sort();
        for path in paths {
            let source = std::fs::read_to_string(&path).unwrap();
            let layouts = build_layouts(Some(&source), &special(), &no_legacy);
            let error = jinja_renderer(&source, &special()).and_then(|r| layouts_with(&r)).err();
            assert_eq!(layouts.format, ChatFormat::Embedded, "{}: {error:?}", path.display());
            let with_system = fill(&layouts.with_system, "SYSTEM TEXT", "USER TEXT");
            let user_only = fill(&layouts.user_only, "", "USER TEXT");
            for prompt in [&with_system, &user_only] {
                let tail = &prompt[prompt.rfind("USER TEXT").unwrap()..];
                assert!(
                    tail.rfind("<think>").is_none_or(|open| tail[open..].contains("</think>")),
                    "{}: open think block",
                    path.display()
                );
            }
            eprintln!("=== {}\n{with_system:?}\n{user_only:?}", path.display());
        }
    }

    #[test]
    fn generation_blocks_are_accepted() {
        let source = "{% for m in messages %}{{ m.content }}{%- generation -%}!{% endgeneration %}{% endfor %}";
        assert_eq!(
            replace_generation_blocks(source),
            "{% for m in messages %}{{ m.content }}{%- if true -%}!{% endif %}{% endfor %}"
        );
        let layouts = build_layouts(Some(source), &special(), &no_legacy);
        assert_eq!(layouts.format, ChatFormat::Embedded);
        assert_eq!(fill(&layouts.user_only, "", "U"), "U!");
        assert_eq!(replace_generation_blocks("a {% unclosed"), "a {% unclosed");
    }

    #[test]
    fn unix_time_converts_to_civil_dates() {
        assert_eq!(
            from_unix(0),
            DateTime { year: 1970, month: 1, day: 1, weekday: 4, hour: 0, minute: 0, second: 0 }
        );
        // 2024-02-29T13:45:30Z, a Thursday.
        assert_eq!(
            from_unix(1_709_214_330),
            DateTime {
                year: 2024,
                month: 2,
                day: 29,
                weekday: 4,
                hour: 13,
                minute: 45,
                second: 30
            }
        );
        // 1969-12-31T23:59:59Z, a Wednesday.
        let t = from_unix(-1);
        assert_eq!((t.year, t.month, t.day, t.weekday, t.second), (1969, 12, 31, 3, 59));
    }

    #[test]
    fn strftime_supports_template_formats() {
        let t = from_unix(1_709_214_330);
        assert_eq!(strftime("%d %b %Y", t), "29 Feb 2024");
        assert_eq!(strftime("%B %d, %Y", t), "February 29, 2024");
        assert_eq!(
            strftime("%A %y-%m-%d %H:%M:%S %% %Q %", t),
            "Thursday 24-02-29 13:45:30 % %Q %"
        );
    }
}
