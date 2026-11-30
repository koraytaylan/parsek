//! A raw-file check that bounds what `hayro-syntax` may decode internally.
//!
//! `hayro-syntax` decodes two kinds of streams on its own, without any
//! output limit and out of this crate's reach: cross-reference streams
//! (while building the object table) and object streams (whenever an object
//! stored in one is resolved; decoded object streams stay cached for the
//! lifetime of the document). Everything else this crate decodes itself,
//! with a cap ([`crate::decode`]). Before the document is handed to the
//! parser, [`check`] therefore establishes, from the raw bytes alone, an
//! upper bound on everything the parser could ever decode internally, and
//! rejects the document when the bound is too large.
//!
//! # How the set of streams is determined
//!
//! The parser can only decode a stream that is a top-level indirect object
//! `N G obj << … >> stream` somewhere in the file (object streams must have
//! a direct cross-reference entry; cross-reference streams are read at file
//! offsets). The check finds **every** `obj` keyword in the file — including
//! inside other streams, since cross-reference offsets may point anywhere —
//! and tokenises the dictionary that follows with a full PDF lexer (strings,
//! hex strings, comments, nesting; no fixed reach), so padding or exotic
//! spellings (`#`-escaped names, abbreviated filter names, `/F` and `/DP`
//! as `hayro-syntax` accepts them, indirect filter values) cannot hide a
//! stream's filter chain. Of those streams, the ones the parser may decode
//! are:
//!
//! * every stream with a `/W` entry (a potential cross-reference stream).
//!   These are decoded here (capped) and their entries parsed, collecting
//!   every object number named as an object stream by a type-2 entry — in
//!   any section, including incremental updates;
//! * every stream whose object number was so collected, or whose `/Type` is
//!   `ObjStm` (the parser's repair mode decodes those while scanning).
//!
//! If any potential cross-reference stream cannot be decoded and parsed
//! here, the check falls back to treating every stream as a potential
//! object stream.
//!
//! # What is guaranteed
//!
//! For unencrypted documents each such stream is decoded with the lenient
//! decoders of [`crate::filters`], which never yield less than the parser's
//! own decoders, over the longest data the parser could take as the
//! stream's body (every candidate `/Length`, direct or indirect, or the
//! distance to the next `endstream`; a decoder fed a longer input never
//! produces less output). The document is accepted
//! only if each stream decodes to at most [`MAX_DECODED_STREAM`] and the
//! potential object streams together to at most [`MAX_OBJECT_STREAMS`]
//! (the parser's cache), and cross-reference streams together to at most
//! [`MAX_XREF_STREAMS`]. Streams whose chain contains an image codec are
//! ignored: the parser refuses to decode those as data. Streams that refer
//! to an external file (`/F` as a file specification) are never opened —
//! neither this check nor `hayro-syntax` touches the file system.
//!
//! # Residual exposure: encrypted documents
//!
//! In encrypted documents object-stream data is ciphertext, so it cannot be
//! measured. Decryption never enlarges data, so the check bounds each such
//! stream by its maximal stored length (the longest `/Length` the parser
//! could use, or the distance to the next `endstream`) times the worst-case
//! expansion of its filters. A Flate object stream may then be at most
//! 64 KiB long (64 MiB decoded) and all of them together at most about
//! 512 KiB ([`MAX_ENCRYPTED_OBJECT_STREAMS`] decoded). So the parser may
//! still allocate up to 512 MiB on a crafted encrypted file. Real encrypted
//! statements stay far below these limits; a document that exceeds them is
//! rejected.
//!
//! # Cost
//!
//! Lexing is limited to a few passes over the file; the decoding work is
//! bounded by the totals above. Pathological files (overlapping or nested
//! fake objects) exhaust the lexing budget and are rejected.

use std::collections::{HashMap, HashSet};

use crate::decode::MAX_DECODED_STREAM;
use crate::filters::{self, Codec, Failure, Predictor, Stage};

/// Total decoded size of all potential object streams.
pub(crate) const MAX_OBJECT_STREAMS: usize = 128 * 1024 * 1024;
/// Total decoded size of all potential cross-reference streams.
pub(crate) const MAX_XREF_STREAMS: usize = 128 * 1024 * 1024;
/// Total worst-case decoded size of potential object streams in encrypted
/// documents.
pub(crate) const MAX_ENCRYPTED_OBJECT_STREAMS: usize = 512 * 1024 * 1024;
/// Lexing budget as a multiple of the file size (plus one MiB).
const LEX_BUDGET_FACTOR: usize = 8;

/// Why a document was rejected; the text is user-presentable.
pub(crate) type Rejection = &'static str;

/// The limits [`check`] enforces.
#[derive(Clone, Copy, Debug)]
struct Limits {
    stream: usize,
    object_streams: usize,
    xref_streams: usize,
    encrypted_object_streams: usize,
}

/// The limits of this crate.
const LIMITS: Limits = Limits {
    stream: MAX_DECODED_STREAM,
    object_streams: MAX_OBJECT_STREAMS,
    xref_streams: MAX_XREF_STREAMS,
    encrypted_object_streams: MAX_ENCRYPTED_OBJECT_STREAMS,
};

/// Checks the raw document; see the module documentation.
pub(crate) fn check(data: &[u8]) -> Result<(), Rejection> {
    check_with(data, LIMITS)
}

fn check_with(data: &[u8], limits: Limits) -> Result<(), Rejection> {
    let scan = Scan::run(data)?;
    let mut targets: HashSet<u32> = HashSet::new();
    let mut all_streams = false;
    let mut xref_total = 0usize;
    for stream in scan.streams.iter().filter(|s| s.dict.w.is_some()) {
        match scan.xref_targets(stream, data, limits.stream) {
            Ok(XrefStream::Entries(numbers, decoded)) => {
                xref_total = xref_total.saturating_add(decoded);
                targets.extend(numbers);
            }
            Ok(XrefStream::Ignored) => {}
            Err(Failure::TooLarge) => return Err(TOO_LARGE),
            Err(Failure::Unsupported) => all_streams = true,
        }
        if xref_total > limits.xref_streams {
            return Err(TOO_LARGE);
        }
    }
    let mut total = 0usize;
    for stream in &scan.streams {
        let candidate = all_streams
            || targets.contains(&stream.number)
            || matches!(&stream.dict.kind, Some(Value::Ref(..)))
            || matches!(&stream.dict.kind, Some(Value::Name(n)) if n == b"ObjStm");
        if !candidate {
            continue;
        }
        let size = if scan.encrypted {
            scan.encrypted_bound(stream, data)
        } else {
            scan.measure(stream, data, limits.stream)?
        };
        if size > limits.stream {
            return Err(TOO_LARGE);
        }
        total = total.saturating_add(size);
        let limit =
            if scan.encrypted { limits.encrypted_object_streams } else { limits.object_streams };
        if total > limit {
            return Err(TOO_LARGE);
        }
    }
    Ok(())
}

const TOO_LARGE: Rejection = "a compressed object stream exceeds the safety limit";
const TOO_COMPLEX: Rejection = "its structure is too convoluted to check safely";

/// A parsed PDF value (only what the check needs is kept).
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Name(Vec<u8>),
    Int(i64),
    Ref(u32),
    Array(Vec<Value>),
    Dict(Vec<(Vec<u8>, Value)>),
    Other,
}

/// The dictionary entries of a stream that matter here.
#[derive(Debug, Default)]
struct StreamDict {
    kind: Option<Value>,
    filter: Option<Value>,
    filter_abbreviated: Option<Value>,
    params: Option<Value>,
    params_abbreviated: Option<Value>,
    length: Option<Value>,
    w: Option<Value>,
    size: Option<Value>,
    index: Option<Value>,
}

#[derive(Debug)]
struct StreamObject {
    number: u32,
    dict: StreamDict,
    /// Offset of the first data byte.
    body: usize,
}

enum XrefStream {
    /// Object numbers named by type-2 entries, and the decoded size.
    Entries(Vec<u32>, usize),
    /// The parser would not decode this stream as a cross-reference stream.
    Ignored,
}

/// Everything learnt from one pass over the raw file.
#[derive(Default)]
struct Scan {
    streams: Vec<StreamObject>,
    /// Direct values of indirect objects that are integers, names or small
    /// arrays, for resolving references in stream dictionaries.
    values: HashMap<u32, Vec<Value>>,
    encrypted: bool,
    /// Offset just past the last `endstream` keyword's start, or the file
    /// length.
    last_end: usize,
}

impl Scan {
    fn run(data: &[u8]) -> Result<Self, Rejection> {
        let mut scan = Self {
            last_end: data.windows(9).rposition(|w| w == b"endstream").unwrap_or(data.len()),
            ..Self::default()
        };
        let mut budget = data.len().saturating_mul(LEX_BUDGET_FACTOR).saturating_add(1 << 20);
        for keyword in [&b"obj"[..], b"trailer"] {
            let mut from = 0;
            while let Some(found) =
                data.get(from..).and_then(|rest| crate::decode::find(rest, keyword))
            {
                let at = from + found;
                from = at + keyword.len();
                let after = data.get(from).copied();
                if after.is_some_and(is_regular)
                    || at > 0 && data.get(at - 1).is_some_and(|b| is_regular(*b))
                {
                    continue;
                }
                let number = if keyword == b"obj" {
                    match object_number(data, at) {
                        Some(number) => Some(number),
                        None => continue,
                    }
                } else {
                    None
                };
                let mut lexer = Lexer { data, pos: from };
                scan.object(&mut lexer, number);
                budget = budget.checked_sub(lexer.pos - from).ok_or(TOO_COMPLEX)?;
            }
        }
        Ok(scan)
    }

    /// Reads the value after `obj` (or `trailer`).
    fn object(&mut self, lexer: &mut Lexer<'_>, number: Option<u32>) {
        let start = lexer.pos;
        let Some(token) = lexer.next() else { return };
        if token != Token::DictOpen {
            if let Some(number) = number {
                lexer.pos = start;
                let value = lexer.value(true, 0);
                if matches!(value, Value::Int(_) | Value::Name(_) | Value::Array(_)) {
                    self.values.entry(number).or_default().push(value);
                }
            }
            return;
        }
        let entries = lexer.dict_entries(true, 0);
        let mut dict = StreamDict::default();
        for (key, value) in entries {
            match key.as_slice() {
                b"Encrypt" => self.encrypted = true,
                b"Type" => dict.kind = Some(value),
                b"Filter" => dict.filter = Some(value),
                b"F" => dict.filter_abbreviated = Some(value),
                b"DecodeParms" => dict.params = Some(value),
                b"DP" => dict.params_abbreviated = Some(value),
                b"Length" => dict.length = Some(value),
                b"W" => dict.w = Some(value),
                b"Size" => dict.size = Some(value),
                b"Index" => dict.index = Some(value),
                _ => {}
            }
        }
        let Some(number) = number else { return };
        lexer.skip_trivia();
        let rest = lexer.data.get(lexer.pos..).unwrap_or_default();
        let Some(after) = rest.strip_prefix(b"stream") else { return };
        let eol = if after.starts_with(b"\n") {
            1
        } else if after.starts_with(b"\r\n") {
            2
        } else if after.starts_with(b"\r") {
            1
        } else {
            return;
        };
        self.streams.push(StreamObject { number, dict, body: lexer.pos + 6 + eol });
    }

    /// Follows a reference to a directly stored value (first definition).
    fn resolve<'v>(&'v self, value: &'v Value) -> &'v Value {
        match value {
            Value::Ref(number) => {
                self.values.get(number).and_then(|v| v.first()).unwrap_or(&Value::Other)
            }
            other => other,
        }
    }

    fn int(&self, value: Option<&Value>) -> Option<i64> {
        match self.resolve(value?) {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// The filter chains the parser could derive from the dictionary: from
    /// `/F` and from `/Filter` (both are tried; the larger result counts).
    fn chains(&self, dict: &StreamDict) -> Vec<Vec<Stage>> {
        let mut chains = Vec::new();
        for (filter, params) in [
            (&dict.filter_abbreviated, dict.params_abbreviated.as_ref().or(dict.params.as_ref())),
            (&dict.filter, dict.params.as_ref().or(dict.params_abbreviated.as_ref())),
        ] {
            if let Some(filter) = filter {
                chains.push(self.chain(filter, params));
            }
        }
        if chains.is_empty() {
            chains.push(Vec::new());
        }
        chains
    }

    fn chain(&self, filter: &Value, params: Option<&Value>) -> Vec<Stage> {
        let names: Vec<&Value> = match self.resolve(filter) {
            Value::Array(items) => items.iter().map(|item| self.resolve(item)).collect(),
            single => vec![single],
        };
        let params: Vec<&Value> = match params.map(|p| self.resolve(p)) {
            Some(Value::Array(items)) => items.iter().map(|item| self.resolve(item)).collect(),
            Some(single) => vec![single],
            None => Vec::new(),
        };
        let mut stages = Vec::new();
        for (index, name) in names.into_iter().enumerate() {
            let Value::Name(name) = name else { continue };
            let Some(mut codec) = Codec::from_name(name) else { continue };
            let mut predictor = Predictor::None;
            if let Some(Value::Dict(entries)) = params.get(index) {
                let get = |key: &[u8], default: i64| {
                    entries
                        .iter()
                        .find(|(k, _)| k == key)
                        .and_then(|(_, v)| self.int(Some(v)))
                        .unwrap_or(default)
                };
                if let Codec::Lzw { .. } = codec {
                    codec = Codec::Lzw { early_change: get(b"EarlyChange", 1) != 0 };
                }
                predictor = Predictor::new(
                    get(b"Predictor", 1),
                    get(b"Colors", 1),
                    get(b"BitsPerComponent", 8),
                    get(b"Columns", 1),
                );
            }
            stages.push(Stage { codec, predictor });
        }
        stages
    }

    /// The longest stored data the parser could take for `stream`: it uses
    /// `/Length` when `endstream` follows at that distance, and otherwise
    /// stops at the next `endstream`. Every possible `/Length` value is
    /// considered; an unresolvable reference allows up to the last
    /// `endstream` in the file.
    fn stored_len(&self, stream: &StreamObject, data: &[u8]) -> usize {
        let rest = data.get(stream.body..).unwrap_or_default();
        let next_end = crate::decode::find(rest, b"endstream").unwrap_or(rest.len());
        let lengths: Vec<i64> = match &stream.dict.length {
            Some(Value::Int(len)) => vec![*len],
            Some(Value::Ref(number)) => match self.values.get(number) {
                Some(values) => values
                    .iter()
                    .filter_map(|v| if let Value::Int(i) = v { Some(*i) } else { None })
                    .collect(),
                None => return self.last_end.saturating_sub(stream.body),
            },
            _ => Vec::new(),
        };
        lengths
            .into_iter()
            .filter_map(|len| usize::try_from(len).ok())
            .filter(|len| *len <= rest.len())
            .fold(next_end, usize::max)
    }

    /// Decoded size of an unencrypted stream; streams with image codecs
    /// count as empty.
    fn measure(
        &self,
        stream: &StreamObject,
        data: &[u8],
        limit: usize,
    ) -> Result<usize, Rejection> {
        let rest = data.get(stream.body..).unwrap_or_default();
        let body = rest.get(..self.stored_len(stream, data)).unwrap_or(rest);
        let mut largest = 0;
        for chain in self.chains(&stream.dict) {
            match filters::decoded_len(body, &chain, limit) {
                Ok(len) => largest = largest.max(len),
                Err(Failure::TooLarge) => return Err(TOO_LARGE),
                Err(Failure::Unsupported) => {}
            }
        }
        Ok(largest)
    }

    /// Worst-case decoded size of an encrypted stream.
    fn encrypted_bound(&self, stream: &StreamObject, data: &[u8]) -> usize {
        let stored = self.stored_len(stream, data);
        self.chains(&stream.dict)
            .iter()
            .filter(|chain| !chain.iter().any(|s| s.codec == Codec::Image))
            .map(|chain| {
                chain.iter().fold(stored, |bound, s| bound.saturating_mul(s.codec.max_ratio()))
            })
            .max()
            .unwrap_or(0)
    }

    /// Decodes a potential cross-reference stream and lists the object
    /// streams its entries name.
    fn xref_targets(
        &self,
        stream: &StreamObject,
        data: &[u8],
        limit: usize,
    ) -> Result<XrefStream, Failure> {
        let dict = &stream.dict;
        let widths: Vec<i64> = match dict.w.as_ref().map(|w| self.resolve(w)) {
            Some(Value::Array(items)) => items.iter().filter_map(|i| self.int(Some(i))).collect(),
            _ => return Err(Failure::Unsupported),
        };
        let [w0, w1, w2] = widths[..] else { return Err(Failure::Unsupported) };
        let (Ok(w0), Ok(w1), Ok(w2)) = (u8::try_from(w0), u8::try_from(w1), u8::try_from(w2))
        else {
            return Ok(XrefStream::Ignored);
        };
        let Some(size) = self.int(dict.size.as_ref()) else { return Ok(XrefStream::Ignored) };
        if w1 == 0 || w1 > 8 {
            return Ok(XrefStream::Ignored);
        }
        // The parser applies `/Filter` (preferring `/F`); measure every
        // reading but parse the one it uses.
        let rest = data.get(stream.body..).unwrap_or_default();
        let body = rest.get(..self.stored_len(stream, data)).unwrap_or(rest);
        let chains = self.chains(dict);
        let mut decoded = None;
        for chain in &chains {
            match filters::decode(body, chain, limit) {
                Ok(bytes) => {
                    if decoded.as_ref().is_none_or(|d: &Vec<u8>| d.len() < bytes.len()) {
                        decoded = Some(bytes);
                    }
                }
                Err(Failure::TooLarge) => return Err(Failure::TooLarge),
                Err(Failure::Unsupported) => return Err(Failure::Unsupported),
            }
        }
        let decoded = decoded.unwrap_or_default();
        let ranges: Vec<i64> = match dict.index.as_ref().map(|i| self.resolve(i)) {
            Some(Value::Array(items)) => items.iter().filter_map(|i| self.int(Some(i))).collect(),
            _ => vec![0, size],
        };
        let width = usize::from(w0) + usize::from(w1) + usize::from(w2);
        let mut numbers = Vec::new();
        let mut entries = decoded.chunks_exact(width.max(1));
        for pair in ranges.as_chunks::<2>().0 {
            let count = usize::try_from(pair[1]).unwrap_or(0);
            for entry in entries.by_ref().take(count) {
                let field = |from: usize, len: u8| {
                    entry
                        .get(from..from + usize::from(len))
                        .unwrap_or_default()
                        .iter()
                        .fold(0u64, |acc, b| acc << 8 | u64::from(*b))
                };
                let kind = if w0 == 0 { 1 } else { field(0, w0) };
                if kind == 2
                    && let Ok(number) = u32::try_from(field(usize::from(w0), w1))
                {
                    numbers.push(number);
                }
            }
        }
        // Entries the parser reads beyond the listed ranges do not exist.
        Ok(XrefStream::Entries(numbers, decoded.len()))
    }
}

/// The object number in `N G obj` ending just before `at`.
fn object_number(data: &[u8], at: usize) -> Option<u32> {
    let mut end = at;
    let skip_space = |end: &mut usize| {
        while *end > 0 && data.get(*end - 1).is_some_and(|b| is_white(*b)) {
            *end -= 1;
        }
    };
    let digits = |end: &mut usize| {
        let stop = *end;
        while *end > 0 && data.get(*end - 1).is_some_and(u8::is_ascii_digit) {
            *end -= 1;
        }
        (stop > *end && stop - *end <= 10).then(|| data.get(*end..stop)).flatten()
    };
    skip_space(&mut end);
    digits(&mut end)?;
    if end > 0 && data.get(end - 1) == Some(&b'-') {
        end -= 1;
    }
    let before = end;
    skip_space(&mut end);
    if end == before {
        return None;
    }
    let number = digits(&mut end)?;
    std::str::from_utf8(number).ok()?.parse().ok()
}

fn is_white(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'\0')
}

fn is_regular(b: u8) -> bool {
    !is_white(b) && !b"()<>[]{}/%".contains(&b)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Name(usize, usize),
    Number(usize, usize),
    Keyword(usize, usize),
    ArrayOpen,
    ArrayClose,
    DictOpen,
    DictClose,
    Other,
}

/// A PDF lexer over the raw file.
struct Lexer<'a> {
    data: &'a [u8],
    pos: usize,
}

/// Nesting beyond this depth is skipped without keeping values.
const MAX_KEEP_DEPTH: usize = 4;
/// Arrays longer than this are not kept (they never describe filters).
const MAX_KEPT_ITEMS: usize = 64;

impl Lexer<'_> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn skip_trivia(&mut self) {
        while let Some(b) = self.peek() {
            if is_white(b) {
                self.pos += 1;
            } else if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn next(&mut self) -> Option<Token> {
        self.skip_trivia();
        let start = self.pos;
        let first = self.peek()?;
        self.pos += 1;
        Some(match first {
            b'/' => {
                while self.peek().is_some_and(is_regular) {
                    self.pos += 1;
                }
                Token::Name(start + 1, self.pos)
            }
            b'[' => Token::ArrayOpen,
            b']' => Token::ArrayClose,
            b'<' if self.peek() == Some(b'<') => {
                self.pos += 1;
                Token::DictOpen
            }
            b'<' => {
                while self.peek().is_some_and(|b| b != b'>') {
                    self.pos += 1;
                }
                self.pos += 1;
                Token::Other
            }
            b'>' if self.peek() == Some(b'>') => {
                self.pos += 1;
                Token::DictClose
            }
            b'(' => {
                let mut depth = 1usize;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    match b {
                        b'\\' => self.pos += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                self.pos = self.pos.min(self.data.len());
                Token::Other
            }
            b if is_regular(b) => {
                while self.peek().is_some_and(is_regular) {
                    self.pos += 1;
                }
                if matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.') {
                    Token::Number(start, self.pos)
                } else {
                    Token::Keyword(start, self.pos)
                }
            }
            _ => Token::Other,
        })
    }

    fn slice(&self, start: usize, end: usize) -> &[u8] {
        self.data.get(start..end).unwrap_or_default()
    }

    /// Reads one value; with `keep`, names, integers, references and small
    /// containers are materialised, otherwise they are skipped.
    fn value(&mut self, keep: bool, depth: usize) -> Value {
        let keep = keep && depth < MAX_KEEP_DEPTH;
        match self.next() {
            Some(Token::Name(start, end)) => {
                if keep {
                    Value::Name(unescape(self.slice(start, end)))
                } else {
                    Value::Other
                }
            }
            Some(Token::Number(start, end)) => {
                let Some(int) = std::str::from_utf8(self.slice(start, end))
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                else {
                    return Value::Other;
                };
                // `N G R` is a reference.
                let save = self.pos;
                if let (Some(Token::Number(..)), Some(Token::Keyword(ks, ke))) =
                    (self.next(), self.next())
                    && self.slice(ks, ke) == b"R"
                {
                    return u32::try_from(int).map_or(Value::Other, Value::Ref);
                }
                self.pos = save;
                Value::Int(int)
            }
            Some(Token::ArrayOpen) => {
                let mut items = Vec::new();
                loop {
                    self.skip_trivia();
                    match self.peek() {
                        None => break,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        Some(b'>') if self.data.get(self.pos + 1) == Some(&b'>') => break,
                        _ => {}
                    }
                    let before = self.pos;
                    let item = self.value(keep && items.len() < MAX_KEPT_ITEMS, depth + 1);
                    if self.pos == before {
                        self.pos += 1;
                    }
                    if keep && items.len() < MAX_KEPT_ITEMS {
                        items.push(item);
                    }
                }
                if keep { Value::Array(items) } else { Value::Other }
            }
            Some(Token::DictOpen) => {
                let entries = self.dict_entries(keep, depth + 1);
                if keep { Value::Dict(entries) } else { Value::Other }
            }
            _ => Value::Other,
        }
    }

    /// Reads dictionary entries up to the closing `>>`.
    fn dict_entries(&mut self, keep: bool, depth: usize) -> Vec<(Vec<u8>, Value)> {
        let mut entries = Vec::new();
        loop {
            let before = self.pos;
            match self.next() {
                None | Some(Token::DictClose) => break,
                Some(Token::Name(start, end)) => {
                    let key = unescape(self.slice(start, end));
                    self.skip_trivia();
                    if self.data.get(self.pos..self.pos + 2) == Some(b">>") {
                        break;
                    }
                    let value = self.value(keep, depth);
                    if keep {
                        entries.push((key, value));
                    }
                }
                // Stray tokens are skipped, as the parser does.
                Some(_) => {}
            }
            if self.pos == before {
                self.pos += 1;
            }
        }
        entries
    }
}

/// Decodes `#xx` escapes in a name.
fn unescape(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    let mut i = 0;
    while i < name.len() {
        if name[i] == b'#'
            && let (Some(h), Some(l)) = (
                name.get(i + 1).and_then(|b| filters::hex_value(*b)),
                name.get(i + 2).and_then(|b| filters::hex_value(*b)),
            )
        {
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(name[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation, reason = "tests")]
mod tests {
    use super::*;
    use crate::filters::tests::zero_bomb;

    const SMALL: Limits = Limits {
        stream: 1 << 20,
        object_streams: 2 << 20,
        xref_streams: 2 << 20,
        encrypted_object_streams: 4 << 20,
    };

    /// A stream object body.
    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        body
    }

    /// Writes numbered objects in order; returns the file and the offsets.
    fn objects(objects: &[(u32, Vec<u8>)]) -> (Vec<u8>, Vec<(u32, usize)>) {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (number, body) in objects {
            offsets.push((*number, out.len()));
            out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        (out, offsets)
    }

    /// Cross-reference stream data naming `target` as the object stream of
    /// object 2 (`/W [1 4 2]`).
    fn xref_rows(target: u32) -> Vec<u8> {
        let mut rows = vec![0, 0, 0, 0, 0, 0xFF, 0xFF];
        rows.extend_from_slice(&[2]);
        rows.extend_from_slice(&target.to_be_bytes());
        rows.extend_from_slice(&[0, 0]);
        rows
    }

    /// A document whose object 7 has dictionary `dict` and data `data`, and
    /// an xref stream that names object 7 as an object stream.
    fn referenced(dict: &str, data: &[u8]) -> Vec<u8> {
        let xref = stream("/Type /XRef /Size 3 /W [1 4 2] /Index [0 3]", &xref_rows(7));
        objects(&[(7, stream(dict, data)), (9, xref)]).0
    }

    fn rejects(data: &[u8]) -> bool {
        check_with(data, SMALL) == Err(TOO_LARGE)
    }

    #[test]
    fn rejects_bombs_however_they_are_spelled() {
        let bomb = zero_bomb(2 << 20);
        let hex: Vec<u8> = bomb.iter().flat_map(|b| format!("{b:02X}").into_bytes()).collect();
        let pad = format!("/Pad ({})", "x".repeat(2 << 20));
        // The reviewer's control and bypasses.
        assert!(rejects(
            &objects(&[(1, stream("/Type /ObjStm /N 1 /First 4 /Filter /FlateDecode", &bomb))]).0
        ));
        assert!(rejects(&referenced("/N 1 /First 4 /Filter /FlateDecode", &bomb)));
        assert!(rejects(&referenced("/Filter [/ASCIIHexDecode /FlateDecode]", &hex)));
        assert!(rejects(
            &objects(&[(1, stream(&format!("/Type /ObjStm {pad} /Filter /FlateDecode"), &bomb))]).0
        ));
        // Escaped names, abbreviations, indirect filter values.
        assert!(rejects(
            &objects(&[(1, stream("/Type /Obj#53tm /Filter /Fl#61teDecode", &bomb))]).0
        ));
        assert!(rejects(&referenced("/F /Fl", &bomb)));
        assert!(rejects(&referenced("/Filter [/AHx /Fl] /DecodeParms [null null]", &hex)));
        let (file, _) = objects(&[
            (3, b"/FlateDecode".to_vec()),
            (1, stream("/Type /ObjStm /Filter 3 0 R", &bomb)),
        ]);
        assert!(rejects(&file));
        // An external-file specification does not hide the filter.
        assert!(rejects(
            &objects(&[(1, stream("/Type /ObjStm /F (bomb.bin) /Filter /FlateDecode", &bomb))]).0
        ));
        // Run-length in front of Flate.
        let run_length: Vec<u8> =
            bomb.chunks(128).flat_map(|c| [&[c.len() as u8 - 1][..], c].concat()).collect();
        assert!(rejects(&referenced("/Filter [/RunLengthDecode /FlateDecode]", &run_length)));
    }

    #[test]
    fn finds_object_streams_named_anywhere() {
        let bomb = zero_bomb(2 << 20);
        // Named only by an incremental update's cross-reference stream.
        let (mut file, _) = objects(&[(7, stream("/Filter /FlateDecode", &bomb))]);
        let update = stream("/Type /XRef /Size 3 /W [1 4 2] /Index [0 3] /Prev 0", &xref_rows(7));
        file.extend_from_slice(b"9 0 obj\n");
        file.extend_from_slice(&update);
        file.extend_from_slice(b"\nendobj\n");
        assert!(rejects(&file));
        // Named by a cross-reference stream with a PNG predictor.
        let rows = xref_rows(7);
        let predicted: Vec<u8> =
            rows.chunks(7).flat_map(|row| [&[0u8][..], row].concat()).collect();
        let len = predicted.len() as u16;
        let mut stored = vec![0x78, 0x01, 0x01];
        stored.extend_from_slice(&len.to_le_bytes());
        stored.extend_from_slice(&(!len).to_le_bytes());
        stored.extend_from_slice(&predicted);
        let xref = stream(
            "/Type /XRef /Size 3 /W [1 4 2] /Index [0 3] /Filter /FlateDecode \
             /DecodeParms << /Predictor 12 /Columns 7 >>",
            &stored,
        );
        assert!(rejects(&objects(&[(7, stream("/Filter /FlateDecode", &bomb)), (9, xref)]).0));
        // Hidden inside the data of another stream.
        let mut inner = b"7 0 obj\n".to_vec();
        inner.extend_from_slice(&stream("/Type /ObjStm /Filter /FlateDecode", &bomb));
        let outer = stream("/Type /XObject /Subtype /Image /Filter /DCTDecode", &inner);
        assert!(rejects(&objects(&[(1, outer)]).0));
        // An unparseable cross-reference stream makes every stream suspect.
        let tiff = stream(
            "/W [1 4 2] /Size 3 /Filter /FlateDecode /DecodeParms << /Predictor 2 >>",
            &stored,
        );
        assert!(rejects(&objects(&[(7, stream("/Filter /FlateDecode", &bomb)), (9, tiff)]).0));
    }

    #[test]
    fn honours_every_possible_length() {
        let bomb = zero_bomb(2 << 20);
        // A stored block containing a decoy `endstream` before the bomb.
        let decoy = b"\nendstream\n";
        let mut data = vec![0x78, 0x01, 0x00, decoy.len() as u8, 0, !(decoy.len() as u8), 0xFF];
        data.extend_from_slice(decoy);
        data.extend_from_slice(&bomb[2..]);
        let with_dict = |dict: &str| {
            let mut body = format!("<< {dict} >>\nstream\n").into_bytes();
            body.extend_from_slice(&data);
            body.extend_from_slice(b"\nendstream");
            body
        };
        let length = data.len().to_string().into_bytes();
        let indirect = with_dict("/Type /ObjStm /Filter /FlateDecode /Length 5 0 R");
        assert!(rejects(&objects(&[(5, length), (1, indirect)]).0));
        // An unresolvable reference allows up to the last `endstream`.
        let dangling = with_dict("/Type /ObjStm /Filter /FlateDecode /Length 6 0 R");
        assert!(rejects(&objects(&[(1, dangling)]).0));
        // Without a length the parser stops at the decoy, as does the check.
        let missing = with_dict("/Type /ObjStm /Filter /FlateDecode");
        assert_eq!(check_with(&objects(&[(1, missing)]).0, SMALL), Ok(()));
    }

    #[test]
    fn bounds_encrypted_documents_by_their_stored_size() {
        let encrypt = b"<< /Root 1 0 R /Encrypt 4 0 R >>";
        let doc = |len: usize| {
            let (mut file, _) =
                objects(&[(1, stream("/Type /ObjStm /Filter /FlateDecode", &vec![7; len]))]);
            file.extend_from_slice(b"trailer\n");
            file.extend_from_slice(encrypt);
            file
        };
        // 2 KiB of ciphertext may inflate to 2 MiB: above the 1 MiB test cap.
        assert!(rejects(&doc(2048)));
        assert_eq!(check_with(&doc(512), SMALL), Ok(()));
    }

    #[test]
    fn accepts_ordinary_documents_and_limits_totals() {
        let small = zero_bomb(600 << 10);
        let one = objects(&[(1, stream("/Type /ObjStm /Filter /FlateDecode", &small))]).0;
        assert_eq!(check_with(&one, SMALL), Ok(()));
        // Four streams below the per-stream cap exceed the total.
        let four: Vec<(u32, Vec<u8>)> =
            (1..=4).map(|n| (n, stream("/Type /ObjStm /Filter /FlateDecode", &small))).collect();
        assert!(rejects(&objects(&four).0));
        // Images are never measured.
        let image =
            objects(&[(1, stream("/Subtype /Image /Filter /FlateDecode", &zero_bomb(2 << 20)))]).0;
        assert_eq!(check_with(&image, SMALL), Ok(()));
        let quartz = include_bytes!("../tests/fixtures/invoice_quartz.pdf");
        assert_eq!(check(quartz), Ok(()));
    }

    #[test]
    fn convoluted_files_exhaust_the_lexing_budget() {
        let nested = b"1 0 obj << /A ".repeat(40_000);
        assert_eq!(check(&nested), Err(TOO_COMPLEX));
        assert_eq!(check(b"%PDF-1.4 1 0 obj << /A (unterminated"), Ok(()));
    }

    #[test]
    fn lexes_tricky_syntax() {
        let (file, _) = objects(&[(
            12,
            b"<< /K (a ) \\( >> stream) /H <0A> % >> stream\n /Type /Obj#53tm /L [1 2 R] /D << /X 1 >> >>"
                .to_vec(),
        )]);
        let scan = Scan::run(&file).unwrap();
        assert!(scan.streams.is_empty());
        assert_eq!(object_number(b"12 0 obj", 5), Some(12));
        assert_eq!(object_number(b"x0 obj", 3), None);
        assert_eq!(unescape(b"A#20B#zz"), b"A B#zz");
    }
}
