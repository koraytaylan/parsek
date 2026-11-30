//! Test-only GBNF parser and recogniser.
//!
//! The parser follows llama.cpp's `llama_grammar_parser` (rule syntax,
//! escapes, where newlines may appear, repetition operators) and is stricter
//! where the crate wants guarantees: rule names must match
//! `[a-z][a-z0-9-]*`, every referenced rule must exist, `root` must exist,
//! no rule may be defined twice, repetition counts must not exceed llama.cpp's
//! limit of 2000, and rules must not be recursive (which rules out left
//! recursion). The recogniser computes the set of input positions each
//! expression can end at, which is exact for any grammar and fast enough for
//! the bounded, non-recursive grammars this crate produces.

use std::collections::{BTreeSet, HashMap};

use crate::grammar::MAX_REPETITION;

#[derive(Debug, Clone)]
enum Expr {
    Literal(Vec<char>),
    Class { negated: bool, ranges: Vec<(char, char)> },
    Rule(usize),
    Sequence(Vec<Expr>),
    Alternatives(Vec<Expr>),
    Repeat { inner: Box<Expr>, min: usize, max: Option<usize> },
}

/// A parsed grammar.
#[derive(Debug)]
pub(crate) struct Grammar {
    names: Vec<String>,
    bodies: Vec<Option<Expr>>,
}

struct Parser<'a> {
    src: &'a [char],
    pos: usize,
    names: Vec<String>,
    bodies: Vec<Option<Expr>>,
    index: HashMap<String, usize>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    fn at(&self, offset: usize) -> Option<char> {
        self.src.get(self.pos + offset).copied()
    }

    fn error<T>(&self, message: &str) -> Result<T, String> {
        let context: String = self.src[self.pos.min(self.src.len())..].iter().take(30).collect();
        Err(format!("{message} at {}: {context:?}", self.pos))
    }

    fn space(&mut self, newline_ok: bool) {
        while let Some(c) = self.peek() {
            match c {
                ' ' | '\t' => self.pos += 1,
                '\r' | '\n' if newline_ok => self.pos += 1,
                '#' => {
                    while self.peek().is_some_and(|c| c != '\r' && c != '\n') {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn rule_id(&mut self, name: &str) -> usize {
        if let Some(&id) = self.index.get(name) {
            return id;
        }
        self.names.push(name.to_owned());
        self.bodies.push(None);
        self.index.insert(name.to_owned(), self.names.len() - 1);
        self.names.len() - 1
    }

    fn name(&mut self) -> Result<String, String> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '-') {
            self.pos += 1;
        }
        let name: String = self.src[start..self.pos].iter().collect();
        let valid = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid { Ok(name) } else { self.error("expecting a rule name [a-z][a-z0-9-]*") }
    }

    fn hex(&mut self, digits: usize) -> Result<char, String> {
        let text: String =
            self.src.get(self.pos..self.pos + digits).unwrap_or(&[]).iter().collect();
        if text.len() != digits || !text.chars().all(|c| c.is_ascii_hexdigit()) {
            return self.error("expecting hex digits");
        }
        self.pos += digits;
        u32::from_str_radix(&text, 16)
            .ok()
            .and_then(char::from_u32)
            .map_or_else(|| self.error("invalid code point"), Ok)
    }

    fn char(&mut self) -> Result<char, String> {
        let Some(c) = self.peek() else { return self.error("unexpected end") };
        self.pos += 1;
        if c != '\\' {
            return Ok(c);
        }
        let Some(escape) = self.peek() else { return self.error("unexpected end") };
        self.pos += 1;
        match escape {
            'x' => self.hex(2),
            'u' => self.hex(4),
            'U' => self.hex(8),
            't' => Ok('\t'),
            'r' => Ok('\r'),
            'n' => Ok('\n'),
            '\\' | '"' | '[' | ']' | '-' => Ok(escape),
            _ => self.error("unknown escape"),
        }
    }

    fn count(&mut self) -> Result<usize, String> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        let text: String = self.src[start..self.pos].iter().collect();
        text.parse().map_or_else(|_| self.error("expecting an int"), Ok)
    }

    fn sequence(&mut self, nested: bool) -> Result<Expr, String> {
        let mut items: Vec<Expr> = Vec::new();
        while let Some(c) = self.peek() {
            let item = match c {
                '"' => {
                    self.pos += 1;
                    let mut chars = Vec::new();
                    while self.peek() != Some('"') {
                        if self.peek().is_none() {
                            return self.error("unterminated literal");
                        }
                        chars.push(self.char()?);
                    }
                    self.pos += 1;
                    Expr::Literal(chars)
                }
                '[' => {
                    self.pos += 1;
                    let negated = self.peek() == Some('^');
                    if negated {
                        self.pos += 1;
                    }
                    let mut ranges = Vec::new();
                    while self.peek() != Some(']') {
                        if self.peek().is_none() {
                            return self.error("unterminated class");
                        }
                        let start = self.char()?;
                        let end = if self.peek() == Some('-') && self.at(1) != Some(']') {
                            self.pos += 1;
                            self.char()?
                        } else {
                            start
                        };
                        ranges.push((start, end));
                    }
                    self.pos += 1;
                    Expr::Class { negated, ranges }
                }
                '(' => {
                    self.pos += 1;
                    self.space(true);
                    let inner = self.alternatives(true)?;
                    if self.peek() != Some(')') {
                        return self.error("expecting ')'");
                    }
                    self.pos += 1;
                    inner
                }
                '*' | '+' | '?' | '{' => {
                    let Some(last) = items.pop() else {
                        return self.error("repetition without item");
                    };
                    self.pos += 1;
                    let (min, max) = match c {
                        '*' => (0, None),
                        '+' => (1, None),
                        '?' => (0, Some(1)),
                        _ => {
                            self.space(nested);
                            let min = self.count()?;
                            self.space(nested);
                            let max = match self.peek() {
                                Some('}') => Some(min),
                                Some(',') => {
                                    self.pos += 1;
                                    self.space(nested);
                                    if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                                        let max = self.count()?;
                                        self.space(nested);
                                        Some(max)
                                    } else {
                                        None
                                    }
                                }
                                _ => return self.error("expecting ',' or '}'"),
                            };
                            if self.peek() != Some('}') {
                                return self.error("expecting '}'");
                            }
                            self.pos += 1;
                            if min > MAX_REPETITION
                                || max.is_some_and(|m| m > MAX_REPETITION || m < min)
                            {
                                return self.error("repetition count out of range");
                            }
                            (min, max)
                        }
                    };
                    Expr::Repeat { inner: Box::new(last), min, max }
                }
                c if c.is_ascii_alphanumeric() || c == '-' => {
                    let name = self.name()?;
                    Expr::Rule(self.rule_id(&name))
                }
                _ => break,
            };
            items.push(item);
            self.space(nested);
        }
        Ok(Expr::Sequence(items))
    }

    fn alternatives(&mut self, nested: bool) -> Result<Expr, String> {
        let mut alternatives = vec![self.sequence(nested)?];
        while self.peek() == Some('|') {
            self.pos += 1;
            self.space(true);
            alternatives.push(self.sequence(nested)?);
        }
        Ok(Expr::Alternatives(alternatives))
    }

    fn rule(&mut self) -> Result<(), String> {
        let name = self.name()?;
        self.space(false);
        if self.src.get(self.pos..self.pos + 3) != Some(&[':', ':', '=']) {
            return self.error("expecting ::=");
        }
        self.pos += 3;
        self.space(true);
        let body = self.alternatives(false)?;
        let id = self.rule_id(&name);
        if self.bodies[id].replace(body).is_some() {
            return self.error(&format!("rule {name} defined twice"));
        }
        match self.peek() {
            None | Some('\n' | '\r') => {}
            Some(_) => return self.error("expecting newline or end"),
        }
        self.space(true);
        Ok(())
    }
}

impl Grammar {
    /// Parses and validates `text`.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let src: Vec<char> = text.chars().collect();
        let mut parser = Parser {
            src: &src,
            pos: 0,
            names: Vec::new(),
            bodies: Vec::new(),
            index: HashMap::new(),
        };
        parser.space(true);
        while parser.peek().is_some() {
            parser.rule()?;
        }
        let grammar = Self { names: parser.names, bodies: parser.bodies };
        for (name, body) in grammar.names.iter().zip(&grammar.bodies) {
            if body.is_none() {
                return Err(format!("undefined rule {name}"));
            }
        }
        if !grammar.has_rule("root") {
            return Err("no root rule".to_owned());
        }
        for id in 0..grammar.names.len() {
            grammar.check_acyclic(id, &mut vec![false; grammar.names.len()])?;
        }
        Ok(grammar)
    }

    /// `true` when a rule named `name` is defined.
    pub(crate) fn has_rule(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    fn check_acyclic(&self, id: usize, in_progress: &mut Vec<bool>) -> Result<(), String> {
        if in_progress[id] {
            return Err(format!("rule {} is recursive", self.names[id]));
        }
        in_progress[id] = true;
        let mut refs = Vec::new();
        if let Some(body) = &self.bodies[id] {
            collect_refs(body, &mut refs);
        }
        for r in refs {
            self.check_acyclic(r, in_progress)?;
        }
        in_progress[id] = false;
        Ok(())
    }

    /// `true` when the whole `input` is generated by the `root` rule.
    pub(crate) fn matches(&self, input: &str) -> bool {
        let chars: Vec<char> = input.chars().collect();
        let root = self.names.iter().position(|n| n == "root").expect("validated");
        self.ends(&Expr::Rule(root), &chars, 0).contains(&chars.len())
    }

    fn ends(&self, expr: &Expr, input: &[char], pos: usize) -> BTreeSet<usize> {
        match expr {
            Expr::Literal(chars) => {
                let end = pos + chars.len();
                if input.get(pos..end) == Some(chars.as_slice()) {
                    BTreeSet::from([end])
                } else {
                    BTreeSet::new()
                }
            }
            Expr::Class { negated, ranges } => match input.get(pos) {
                Some(&c) if ranges.iter().any(|&(a, b)| a <= c && c <= b) != *negated => {
                    BTreeSet::from([pos + 1])
                }
                _ => BTreeSet::new(),
            },
            Expr::Rule(id) => self.ends(self.bodies[*id].as_ref().expect("validated"), input, pos),
            Expr::Sequence(items) => {
                let mut positions = BTreeSet::from([pos]);
                for item in items {
                    positions = positions.iter().flat_map(|&p| self.ends(item, input, p)).collect();
                    if positions.is_empty() {
                        break;
                    }
                }
                positions
            }
            Expr::Alternatives(alternatives) => {
                alternatives.iter().flat_map(|a| self.ends(a, input, pos)).collect()
            }
            Expr::Repeat { inner, min, max } => {
                let mut results = BTreeSet::new();
                if *min == 0 {
                    results.insert(pos);
                }
                let mut seen = BTreeSet::from([pos]);
                let mut frontier = BTreeSet::from([pos]);
                let mut count = 0;
                while !frontier.is_empty() && max.is_none_or(|m| count < m) {
                    count += 1;
                    let next: BTreeSet<usize> =
                        frontier.iter().flat_map(|&p| self.ends(inner, input, p)).collect();
                    if count >= *min {
                        results.extend(next.iter().copied());
                    }
                    frontier = if max.is_none() {
                        next.difference(&seen).copied().collect()
                    } else {
                        next
                    };
                    seen.extend(frontier.iter().copied());
                }
                results
            }
        }
    }
}

fn collect_refs(expr: &Expr, out: &mut Vec<usize>) {
    match expr {
        Expr::Rule(id) => out.push(*id),
        Expr::Sequence(items) | Expr::Alternatives(items) => {
            for item in items {
                collect_refs(item, out);
            }
        }
        Expr::Repeat { inner, .. } => collect_refs(inner, out),
        Expr::Literal(_) | Expr::Class { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn parses_and_matches_basic_constructs() {
        let g = Grammar::parse(
            "# comment\nroot ::= \"a\" b{2,3} (c | \"\\x41\")? [^x-z]* \"é\"\nb ::= [0-9]\nc ::= \"\\\"\" | \"\\n\"\n",
        )
        .unwrap();
        for ok in ["a12é", "a123é", "a12\"é", "a12Aé", "a12\nqqé"] {
            assert!(g.matches(ok), "{ok:?}");
        }
        for bad in ["a1é", "a12y3é", "a12xé", "a12", "b12é"] {
            assert!(!g.matches(bad), "{bad:?}");
        }
    }

    #[test]
    fn rejects_malformed_grammars() {
        for bad in [
            "root ::= missing\n",
            "start ::= \"a\"\n",
            "root ::= \"a\nroot ::= \"b\"\n",
            "root ::= \"a\"\nroot ::= \"b\"\n",
            "Root ::= \"a\"\n",
            "root ::= x\nx ::= \"a\" x?\n",
            "root ::= x\nx ::= x \"a\" | \"a\"\n",
            "root ::= \"a\"{0,2001}\n",
            "root ::= \"a\"{3,2}\n",
            "root ::= \"\\q\"\n",
            "root ::= [a-\n",
            "root ::= \"a\" \"b\" ) \n",
            "root := \"a\"\n",
            "root ::= * \"a\"\n",
        ] {
            assert!(Grammar::parse(bad).is_err(), "{bad:?}");
        }
    }
}
