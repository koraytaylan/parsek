//! GBNF syntax validation ahead of llama.cpp.
//!
//! llama.cpp's grammar parser reports syntax errors by writing the error *and
//! the whole grammar* straight to `stderr` (bypassing the log callback) and
//! returning a null sampler, so the caller would learn nothing but "it failed"
//! while the terminal fills with noise. This module re-implements the parser's
//! acceptance rules (`llama-grammar.cpp`, `llama_grammar_parser::parse`) as a
//! validator that produces a precise, positioned message instead. A grammar
//! that passes is then compiled by llama.cpp itself; the checks llama.cpp
//! performs after parsing (left recursion, missing root) report through the
//! regular log callback.
//!
//! Every condition under which llama.cpp's parser throws (and therefore
//! prints) is mirrored, including its repetition limit: the product of nested
//! repetition counts, computed from the number of rules each item stands for
//! exactly as `parse_sequence` does, may not exceed 2000.
//!
//! Deliberate differences, all stricter than llama.cpp: `{m,n}` with `n < m` is
//! rejected (llama.cpp computes `n - m` unsigned and allocates rules until
//! memory runs out); parenthesised groups may nest at most [`MAX_NESTING`]
//! levels (bounding recursion on hostile input); and the estimated expansion
//! is capped at [`MAX_ELEMENTS`] grammar elements (bounding memory).

use std::collections::BTreeSet;

/// Maximum nesting depth of parenthesised groups.
const MAX_NESTING: usize = 64;
/// llama.cpp's `MAX_REPETITION_THRESHOLD`.
const MAX_REPETITIONS: u64 = 2000;
/// Upper bound on the grammar elements llama.cpp may allocate for one grammar
/// (each is 8 bytes; repetitions copy their operand). Real extraction grammars
/// stay far below; this only stops memory blow-ups from pathological input.
const MAX_ELEMENTS: u64 = 4_000_000;

/// Checks that `grammar` is syntactically valid GBNF with a `root` rule and no
/// undefined rule references.
///
/// `is_single_token` decides whether a `<token>` literal names exactly one
/// token of the model's vocabulary.
///
/// # Errors
///
/// A human-readable description of the first problem found.
pub(crate) fn validate(
    grammar: &str,
    is_single_token: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let mut parser = Parser {
        text: grammar,
        src: grammar.as_bytes(),
        defined: BTreeSet::new(),
        referenced: Vec::new(),
        names: BTreeSet::new(),
        generated: 0,
        elements: 0,
        is_single_token,
    };
    let mut pos = parser.space(0, true);
    if pos >= parser.src.len() {
        return Err("the grammar is empty".into());
    }
    while pos < parser.src.len() {
        pos = parser.rule(pos)?;
    }
    if let Some(name) = parser.referenced.iter().find(|name| !parser.defined.contains(*name)) {
        return Err(format!("the rule `{name}` is used but never defined"));
    }
    if !parser.defined.contains("root") {
        return Err("the grammar has no `root` rule".into());
    }
    Ok(())
}

struct Parser<'a> {
    text: &'a str,
    src: &'a [u8],
    defined: BTreeSet<&'a str>,
    referenced: Vec<&'a str>,
    /// Every rule name seen (llama.cpp assigns each a symbol id).
    names: BTreeSet<&'a str>,
    /// Rules llama.cpp synthesises for groups and repetitions.
    generated: u64,
    /// Estimated grammar elements llama.cpp will allocate.
    elements: u64,
    is_single_token: &'a dyn Fn(&str) -> bool,
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-'
}

impl Parser<'_> {
    /// The byte at `pos`, or NUL past the end (mirrors the C string parser).
    fn at(&self, pos: usize) -> u8 {
        self.src.get(pos).copied().unwrap_or(0)
    }

    fn error(&self, what: &str, pos: usize) -> String {
        let before = self.text.get(..pos).unwrap_or(self.text);
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
        format!("{what} at line {line}, column {column}")
    }

    fn space(&self, mut pos: usize, newline_ok: bool) -> usize {
        loop {
            match self.at(pos) {
                b' ' | b'\t' => pos += 1,
                b'\r' | b'\n' if newline_ok => pos += 1,
                b'#' => {
                    while !matches!(self.at(pos), 0 | b'\r' | b'\n') {
                        pos += 1;
                    }
                }
                _ => return pos,
            }
        }
    }

    fn name(&self, pos: usize) -> Result<usize, String> {
        let mut end = pos;
        while is_word(self.at(end)) {
            end += 1;
        }
        if end == pos { Err(self.error("expecting a rule name", pos)) } else { Ok(end) }
    }

    fn int(&self, pos: usize) -> Result<(u64, usize), String> {
        let mut end = pos;
        while self.at(end).is_ascii_digit() {
            end += 1;
        }
        if end == pos {
            return Err(self.error("expecting an integer", pos));
        }
        let value = self.text[pos..end]
            .parse::<u64>()
            .map_err(|_| self.error("integer is too large", pos))?;
        Ok((value, end))
    }

    /// One (possibly escaped) character inside a literal or class.
    fn char(&self, pos: usize) -> Result<usize, String> {
        match self.at(pos) {
            0 if pos >= self.src.len() => Err("unexpected end of the grammar".into()),
            b'\\' => {
                let hex = |size: usize| -> Result<usize, String> {
                    let start = pos + 2;
                    let digits = self.src.get(start..start + size);
                    if digits.is_some_and(|d| d.iter().all(u8::is_ascii_hexdigit)) {
                        Ok(start + size)
                    } else {
                        Err(self.error(&format!("expecting {size} hex digits"), start))
                    }
                };
                match self.at(pos + 1) {
                    b'x' => hex(2),
                    b'u' => hex(4),
                    b'U' => hex(8),
                    b't' | b'r' | b'n' | b'\\' | b'"' | b'[' | b']' | b'-' => Ok(pos + 2),
                    _ => Err(self.error("unknown escape sequence", pos)),
                }
            }
            _ => Ok(pos + self.text[pos..].chars().next().map_or(1, char::len_utf8)),
        }
    }

    /// `<[id]>` or `<text>` starting at `pos`.
    fn token(&self, pos: usize) -> Result<usize, String> {
        if self.at(pos) != b'<' {
            return Err(self.error("expecting '<'", pos));
        }
        if self.at(pos + 1) == b'[' {
            let (id, end) = self.int(pos + 2)?;
            if u32::try_from(id).is_err() {
                return Err(self.error("token id is too large", pos + 2));
            }
            if self.at(end) != b']' {
                return Err(self.error("expecting ']'", end));
            }
            if self.at(end + 1) != b'>' {
                return Err(self.error("expecting '>'", end + 1));
            }
            return Ok(end + 2);
        }
        let mut end = pos + 1;
        while !matches!(self.at(end), 0 | b'>') {
            end += 1;
        }
        if self.at(end) != b'>' {
            return Err(self.error("expecting '>'", end));
        }
        let literal = &self.text[pos..=end];
        if !(self.is_single_token)(literal) {
            return Err(
                self.error(&format!("`{literal}` is not a single token of this model"), pos)
            );
        }
        Ok(end + 1)
    }

    fn rule(&mut self, pos: usize) -> Result<usize, String> {
        let name_end = self.name(pos)?;
        let name = &self.text[pos..name_end];
        self.defined.insert(name);
        self.names.insert(name);
        let mut pos = self.space(name_end, false);
        if !self.src[pos..].starts_with(b"::=") {
            return Err(self.error("expecting '::='", pos));
        }
        pos = self.space(pos + 3, true);
        pos = self.alternates(pos, false, 0)?;
        match self.at(pos) {
            b'\r' => pos += if self.at(pos + 1) == b'\n' { 2 } else { 1 },
            b'\n' => pos += 1,
            0 if pos >= self.src.len() => {}
            _ => return Err(self.error("expecting a newline or the end of the grammar", pos)),
        }
        Ok(self.space(pos, true))
    }

    fn alternates(&mut self, pos: usize, nested: bool, depth: usize) -> Result<usize, String> {
        let mut pos = self.sequence(pos, nested, depth)?;
        while self.at(pos) == b'|' {
            pos = self.space(pos + 1, true);
            pos = self.sequence(pos, nested, depth)?;
        }
        Ok(pos)
    }

    #[allow(clippy::too_many_lines, reason = "one arm per GBNF construct, mirroring llama.cpp")]
    fn sequence(&mut self, mut pos: usize, nested: bool, depth: usize) -> Result<usize, String> {
        // Mirrors `last_sym_start` / `n_prev_rules` of llama.cpp's
        // `parse_sequence`: `last_len` is the number of grammar elements the
        // repetition operators would apply to (0 = none), `n_prev` the number
        // of rules those elements stand for.
        let mut last_len: u64 = 0;
        let mut n_prev: u64 = 1;
        self.grow(1, pos)?; // ALT/END marker of this alternative
        loop {
            match self.at(pos) {
                b'"' => {
                    pos += 1;
                    last_len = 0;
                    n_prev = 1;
                    while self.at(pos) != b'"' {
                        pos = self.char(pos)?;
                        last_len += 1;
                    }
                    self.grow(last_len, pos)?;
                    pos = self.space(pos + 1, nested);
                }
                b'[' => {
                    pos += 1;
                    if self.at(pos) == b'^' {
                        pos += 1;
                    }
                    last_len = 0;
                    n_prev = 1;
                    while self.at(pos) != b']' {
                        pos = self.char(pos)?;
                        last_len += 1;
                        if self.at(pos) == b'-' && self.at(pos + 1) != b']' {
                            pos = self.char(pos + 1)?;
                            last_len += 1;
                        }
                    }
                    self.grow(last_len, pos)?;
                    pos = self.space(pos + 1, nested);
                }
                b'<' | b'!' => {
                    let start = if self.at(pos) == b'!' { pos + 1 } else { pos };
                    pos = self.space(self.token(start)?, nested);
                    (last_len, n_prev) = (1, 1);
                    self.grow(1, pos)?;
                }
                c if is_word(c) => {
                    let end = self.name(pos)?;
                    let name = &self.text[pos..end];
                    self.referenced.push(name);
                    self.names.insert(name);
                    pos = self.space(end, nested);
                    (last_len, n_prev) = (1, 1);
                    self.grow(1, pos)?;
                }
                b'(' => {
                    if depth >= MAX_NESTING {
                        return Err(self.error("groups are nested too deeply", pos));
                    }
                    let symbols_before = self.symbols();
                    self.generated += 1;
                    pos = self.space(pos + 1, true);
                    pos = self.alternates(pos, true, depth + 1)?;
                    if self.at(pos) != b')' {
                        return Err(self.error("expecting ')'", pos));
                    }
                    n_prev = (self.symbols() - symbols_before).max(1);
                    last_len = 1;
                    self.grow(2, pos)?;
                    pos = self.space(pos + 1, nested);
                }
                b'.' => {
                    pos = self.space(pos + 1, nested);
                    (last_len, n_prev) = (1, 1);
                    self.grow(1, pos)?;
                }
                op @ (b'*' | b'+' | b'?') => {
                    let (min, max) = match op {
                        b'*' => (0, None),
                        b'+' => (1, None),
                        _ => (0, Some(1)),
                    };
                    self.repeat(pos, min, max, &mut last_len, &mut n_prev)?;
                    pos = self.space(pos + 1, nested);
                }
                b'{' => {
                    let at = pos;
                    pos = self.space(pos + 1, nested);
                    let (min, end) = self.int(pos)?;
                    pos = self.space(end, nested);
                    let mut max = Some(min);
                    match self.at(pos) {
                        b'}' => pos = self.space(pos + 1, nested),
                        b',' => {
                            pos = self.space(pos + 1, nested);
                            max = None;
                            if self.at(pos).is_ascii_digit() {
                                let (value, end) = self.int(pos)?;
                                max = Some(value);
                                pos = self.space(end, nested);
                            }
                            if self.at(pos) != b'}' {
                                return Err(self.error("expecting '}'", pos));
                            }
                            pos = self.space(pos + 1, nested);
                        }
                        _ => return Err(self.error("expecting ',' or '}'", pos)),
                    }
                    if min > MAX_REPETITIONS {
                        return Err(
                            self.error(&format!("more than {MAX_REPETITIONS} repetitions"), at)
                        );
                    }
                    // llama.cpp treats an upper bound above the threshold as unbounded.
                    let max = max.filter(|&m| m <= MAX_REPETITIONS);
                    self.repeat(at, min, max, &mut last_len, &mut n_prev)?;
                }
                _ => return Ok(pos),
            }
        }
    }

    /// Mirrors llama.cpp's `handle_repetitions` (`max == None`: unbounded).
    fn repeat(
        &mut self,
        pos: usize,
        min: u64,
        max: Option<u64>,
        last_len: &mut u64,
        n_prev: &mut u64,
    ) -> Result<(), String> {
        if *last_len == 0 {
            return Err(self.error("expecting an item before the repetition", pos));
        }
        if let Some(max) = max
            && max < min
        {
            // llama.cpp would compute `max - min` unsigned and loop "forever".
            return Err(self.error("the repetition's upper bound is below its lower bound", pos));
        }
        let total = match max {
            Some(max) if max > 0 => max,
            _ if min > 0 => min,
            _ => 1,
        };
        if n_prev.saturating_mul(total) > MAX_REPETITIONS {
            return Err(self.error(
                &format!(
                    "the repetition expands to more than {MAX_REPETITIONS} rules (nested \
                     repetitions multiply)"
                ),
                pos,
            ));
        }
        let optional = max.map_or(1, |max| max - min);
        self.generated += optional;
        // `min - 1` extra copies in place, plus `optional` helper rules each
        // holding a copy and up to three markers.
        let size = min
            .saturating_sub(1)
            .saturating_mul(*last_len)
            .saturating_add(optional.saturating_mul(last_len.saturating_add(3)));
        self.grow(size, pos)?;
        *last_len = min.saturating_mul(*last_len).saturating_add(u64::from(optional > 0));
        *n_prev = n_prev.saturating_mul(total);
        Ok(())
    }

    /// Accounts for `elements` more grammar elements in llama.cpp's expansion.
    fn grow(&mut self, elements: u64, pos: usize) -> Result<(), String> {
        self.elements = self.elements.saturating_add(elements);
        if self.elements > MAX_ELEMENTS {
            return Err(self
                .error(&format!("the grammar expands to more than {MAX_ELEMENTS} elements"), pos));
        }
        Ok(())
    }

    /// llama.cpp's `symbol_ids.size()`: distinct names plus generated rules.
    fn symbols(&self) -> u64 {
        (self.names.len() as u64).saturating_add(self.generated)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    fn check(grammar: &str) -> Result<(), String> {
        validate(grammar, &|token| token == "<|im_end|>")
    }

    #[test]
    fn accepts_valid_grammars() {
        let grammars = [
            "root ::= \"yes\" | \"no\"",
            "root ::= object\nobject ::= \"{\" ws pair? ws \"}\"\npair ::= [a-z]+ \":\" [0-9]{1,3}\nws ::= [ \\t\\n]*\n",
            "# comment\nroot ::= ( \"a\" | \"b\" )* \"\\u00e9\" \"\\x41\" \"\\U0001F389\" . [^\"\\\\]\n",
            "root ::= \"x\"{2} \"y\"{1,} \"z\"{0,5} \"w\"{3,3}\r\n",
            "root ::= <|im_end|> !<[42]> <[7]>",
            "root ::= (\n  \"a\"\n  | \"b\"\n)",
            "root ::= \"日本\" [ä-ü]",
            "root ::= \"\"",
            "root ::= [] \"a\"",
        ];
        for grammar in grammars {
            assert_eq!(check(grammar), Ok(()), "{grammar}");
        }
    }

    #[test]
    fn rejects_invalid_grammars_with_positions() {
        let cases = [
            ("", "the grammar is empty"),
            ("  # only a comment\n", "the grammar is empty"),
            ("root = \"a\"", "expecting '::=' at line 1, column 6"),
            ("root ::= \"a", "unexpected end of the grammar"),
            ("root ::= [a-", "unexpected end of the grammar"),
            ("root ::= \"\\q\"", "unknown escape sequence at line 1, column 11"),
            ("root ::= \"\\x4\"", "expecting 2 hex digits at line 1, column 13"),
            ("root ::= ( \"a\" ", "expecting ')' at line 1, column 16"),
            ("root ::= * \"a\"", "expecting an item before the repetition at line 1, column 10"),
            ("root ::= \"\"+", "expecting an item before the repetition at line 1, column 12"),
            ("root ::= \"a\"{x}", "expecting an integer at line 1, column 14"),
            ("root ::= \"a\"{1;", "expecting ',' or '}' at line 1, column 15"),
            ("root ::= \"a\"{2001}", "more than 2000 repetitions at line 1, column 13"),
            ("root ::= \"a\"{99999999999999999999}", "integer is too large at line 1, column 14"),
            ("root ::= other", "the rule `other` is used but never defined"),
            ("item ::= \"a\"", "the grammar has no `root` rule"),
            (
                "root ::= \"a\" )",
                "expecting a newline or the end of the grammar at line 1, column 14",
            ),
            (
                "root ::= <|nope|>",
                "`<|nope|>` is not a single token of this model at line 1, column 10",
            ),
            ("root ::= <[99999999999]>", "token id is too large at line 1, column 12"),
            ("root ::= <[1>", "expecting ']' at line 1, column 13"),
            ("root ::= \"a\"\n::=", "expecting a rule name at line 2, column 1"),
        ];
        for (grammar, expected) in cases {
            assert_eq!(check(grammar), Err(expected.to_owned()), "{grammar:?}");
        }
    }

    /// The extraction grammar generated by parsek-extract.
    const EXTRACT: &str = r#"root ::= "{\"rows\":[" row "]}"
row ::= "{" "\"Date\":" ws date "," ws "\"Total\":" ws number "," ws "\"Vendor\":" ws text "}"
ws ::= " "?
date ::= "\"" [12] [0-9] [0-9] [0-9] "-" ("0" [1-9] | "1" [0-2]) "-" ("0" [1-9] | [12] [0-9] | "3" [01]) "\"" | "null"
number ::= num | "null"
text ::= string | "null"
num ::= "-"? ("0" | [1-9] [0-9]{0,14}) ("." [0-9]{1,6})?
string ::= "\"" char{0,2000} "\""
char ::= [^"\\\x00-\x1F\x7F] | "\\" ["\\/]
"#;

    #[test]
    fn extraction_grammar_is_accepted() {
        assert_eq!(check(EXTRACT), Ok(()));
    }

    #[test]
    fn inverted_bounds_are_rejected() {
        // llama.cpp would allocate rules until memory runs out.
        let error = check("root ::= \"a\"{3,1}").unwrap_err();
        assert!(
            error.starts_with("the repetition's upper bound is below its lower bound"),
            "{error}"
        );
        assert!(check("root ::= \"a\"{2,2}").is_ok());
        // An upper bound beyond the threshold means "unbounded" in llama.cpp.
        assert!(check("root ::= \"a\"{5,3000}").is_ok());
    }

    #[test]
    fn llama_cpp_rule_limit_is_mirrored() {
        // 1 group rule + 100 repetition rules inside, times 100 > 2000.
        let error = check("root ::= (\"a\"{0,100}){0,100}").unwrap_err();
        assert!(error.starts_with("the repetition expands to more than 2000 rules"), "{error}");
        assert!(check("root ::= (\"a\"{0,20}){0,100}").is_err());
        assert!(check("root ::= (\"a\"{0,19}){0,100}").is_ok());
        assert!(check("root ::= \"a\"{0,2000}").is_ok());
        assert!(check("root ::= \"a\"{0,20}{0,100}").is_ok());
        assert!(check("root ::= \"a\"{0,20}{0,101}").is_err());
        // Names first seen inside a group count as rules of that group.
        let names: Vec<String> = (0..2000).map(|i| format!("r{i}")).collect();
        let rules: String = names.iter().flat_map(|n| [n.as_str(), " ::= \"x\"\n"]).collect();
        let grouped = format!("root ::= ({})?\n{rules}", names.join(" "));
        assert!(check(&grouped).unwrap_err().contains("more than 2000 rules"));
        // Defined earlier, the names are no longer new inside the group.
        let defined_first = format!("{rules}root ::= ({})?\n", names.join(" "));
        assert_eq!(check(&defined_first), Ok(()));
    }

    #[test]
    fn expansion_size_is_bounded() {
        let long = "a".repeat(3000);
        let error = check(&format!("root ::= \"{long}\"{{2000}}")).unwrap_err();
        assert!(error.starts_with("the grammar expands to more than"), "{error}");
        assert_eq!(check(&format!("root ::= \"{long}\"{{100}}")), Ok(()));
    }

    #[test]
    fn deep_nesting_is_rejected_instead_of_overflowing_the_stack() {
        let deep = format!("root ::= {}\"a\"{}", "(".repeat(100_000), ")".repeat(100_000));
        assert!(check(&deep).unwrap_err().starts_with("groups are nested too deeply"));
        let ok = format!("root ::= {}\"a\"{}", "(".repeat(MAX_NESTING), ")".repeat(MAX_NESTING));
        assert_eq!(check(&ok), Ok(()));
    }

    #[test]
    fn repetition_of_nothing_leaves_no_item() {
        assert!(check("root ::= \"a\"{0} *").is_err());
        assert!(check("root ::= \"a\"{0,0}?").is_err());
        assert_eq!(check("root ::= \"a\"{0,1}*"), Ok(()));
    }
}
