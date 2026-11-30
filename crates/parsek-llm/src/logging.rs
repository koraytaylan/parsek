//! Bridge from llama.cpp/ggml's log callback to the `log` facade.
//!
//! llama.cpp is chatty (every model load prints hundreds of lines) and its
//! messages describe internals, not user-facing events. Everything is therefore
//! demoted: errors and warnings become `debug`, the rest `trace`, all under the
//! target `llama.cpp`. Nothing is ever written to stdout/stderr.
//!
//! llama.cpp reports some failures (bad grammar, unknown architecture, failed
//! allocations) *only* through the log before returning a null pointer. To turn
//! those into precise [`crate::Error`]s, [`capture_errors`] records the error
//! lines emitted on the current thread while a closure runs.

use std::cell::RefCell;

/// Log target used for every forwarded message.
const TARGET: &str = "llama.cpp";

/// At most this many error lines are kept per capture.
const MAX_CAPTURED_LINES: usize = 16;
/// Captured lines are truncated to this many bytes.
const MAX_LINE_BYTES: usize = 512;

/// Severity reported by llama.cpp/ggml.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeLevel {
    Error,
    Warn,
    Info,
    Debug,
    /// Continues the previous message (same severity).
    Continuation,
}

#[derive(Default)]
struct ThreadState {
    /// Text of a message that has not been terminated by a newline yet.
    pending: String,
    /// Severity of the message being assembled.
    level: Option<NativeLevel>,
    /// Error lines recorded while a capture is active.
    captured: Option<Vec<String>>,
}

thread_local! {
    static STATE: RefCell<ThreadState> = RefCell::new(ThreadState::default());
}

/// Receives one callback invocation from llama.cpp/ggml.
///
/// Messages may arrive in pieces (without a trailing newline, or as
/// continuations); they are assembled per thread and emitted line by line.
pub(crate) fn forward(level: NativeLevel, text: &str) {
    STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        let state = &mut *state;
        if level != NativeLevel::Continuation {
            if state.level.is_some() && !state.pending.is_empty() {
                flush(state);
            }
            state.level = Some(level);
        }
        state.pending.push_str(text);
        if state.pending.ends_with('\n') {
            flush(state);
        }
    });
}

fn flush(state: &mut ThreadState) {
    let level = state.level.unwrap_or(NativeLevel::Debug);
    for line in state.pending.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let facade_level = match level {
            NativeLevel::Error | NativeLevel::Warn => log::Level::Debug,
            NativeLevel::Info | NativeLevel::Debug | NativeLevel::Continuation => log::Level::Trace,
        };
        log::log!(target: TARGET, facade_level, "{line}");
        if level == NativeLevel::Error
            && let Some(captured) = state.captured.as_mut()
            && captured.len() < MAX_CAPTURED_LINES
        {
            captured.push(truncate(line, MAX_LINE_BYTES).to_owned());
        }
    }
    state.pending.clear();
}

fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Runs `f`, returning its result together with the llama.cpp error lines it
/// logged on this thread.
pub(crate) fn capture_errors<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    STATE.with(|state| state.borrow_mut().captured = Some(Vec::new()));
    let result = f();
    let captured = STATE.with(|state| {
        let mut state = state.borrow_mut();
        if !state.pending.is_empty() {
            flush(&mut state);
        }
        state.captured.take().unwrap_or_default()
    });
    (result, captured)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn captures_only_errors_and_assembles_continuations() {
        let ((), lines) = capture_errors(|| {
            forward(NativeLevel::Info, "loading\n");
            forward(NativeLevel::Error, "failed to parse ");
            forward(NativeLevel::Continuation, "grammar\n");
            forward(NativeLevel::Warn, "careful\n");
            forward(NativeLevel::Error, "second\nthird\n");
        });
        assert_eq!(lines, ["failed to parse grammar", "second", "third"]);
    }

    #[test]
    fn unterminated_message_is_flushed_by_the_next_one() {
        let ((), lines) = capture_errors(|| {
            forward(NativeLevel::Error, "no newline");
            forward(NativeLevel::Info, "other\n");
        });
        assert_eq!(lines, ["no newline"]);
    }

    #[test]
    fn nothing_is_captured_outside_a_capture() {
        forward(NativeLevel::Error, "before\n");
        let ((), lines) = capture_errors(|| ());
        assert!(lines.is_empty());
    }

    #[test]
    fn captured_lines_are_bounded() {
        let long = "é".repeat(MAX_LINE_BYTES);
        let ((), lines) = capture_errors(|| {
            for _ in 0..(MAX_CAPTURED_LINES * 2) {
                forward(NativeLevel::Error, &format!("{long}\n"));
            }
        });
        assert_eq!(lines.len(), MAX_CAPTURED_LINES);
        assert!(lines.iter().all(|line| line.len() <= MAX_LINE_BYTES));
    }
}
